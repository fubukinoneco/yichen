"""Exercise the actual formal-memory UI in a headless browser, without screenshots."""

from pathlib import Path
import os

from playwright.sync_api import TimeoutError as PlaywrightTimeoutError, expect, sync_playwright


ROOT = Path(__file__).resolve().parents[2]
UI = ROOT / "core/beichen_hub/native_ui"
SETUP = r"""
const app=document.querySelector('#app'),byId=id=>document.getElementById(id);
const escapeHtml=value=>String(value??'').replace(/[&<>"']/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
const v3View='xingshi-memory-formal',mountV3PageFrame=()=>{};
const fixture=window.fixture={calls:[],failure:'',tick:1,targets:{},delayTargets:false,pendingTargets:[],delayWrites:false,pendingWrites:[],actor:'PID_explicit_admin'};
async function hostRequest(action){if(action!=='tool_approval_settings')throw Error('unexpected_hint_action');return {protected_actor_hint:{schema_version:1,actor_person_id:fixture.actor,reauth_available:true}};}
function memoryTarget(id){return {canonical_memory_id:id,workspace_id:'workspace-test',created_at:'2026-09-01T00:00:00Z',modified_at:'2026-09-01T00:00:01Z',zones:{
  zone_schema_version:1,canonical_memory_id:id,memory_type:'human_message.text',
  path:{ingress_domain:'qq',stable_endpoint:'account-test',activity_scope:'group-test'},
  source_identity:{actor:{display_name_snapshot:'Alice'},source:{channel_account_id:'user-test'},identity_snapshot:{}},
  body_parts:[{kind:'text',text:'Full text <script>not executable</script>\n'+('long body '.repeat(1000))}],relations:[],memory_status:{state:'complete',objective_report:null}
}};}
async function xingshiFormalHostRequest(action,payload){
  fixture.calls.push({action,payload:structuredClone(payload)});
  if(action==='business_query'){
    if(payload.limit>50)throw new Error('page_limit_exceeded');
    const all=payload.dataset==='formal_memory';
    return {dataset:payload.dataset,total:105,page_complete:true,records:Array.from({length:Math.min(payload.limit,105-payload.offset)},(_,i)=>({
      record_id:'memory-'+(i+payload.offset),source_channel:'qq / account-test',source_activity_scope:'group-test',sender_label:'Alice',
      content_preview:all?'system hint and conversation':'Hello from dialogue',content_preview_truncated:true,
      memory_type:all?'system_hint.internal':'human_message.text',memory_status:'complete',modified_at:'2026-09-01T00:00:01Z'
    }))};
  }
  const id=payload.canonical_memory_id;
  fixture.targets[id]??=memoryTarget(id);
  if(action==='memory_maintenance_target'){
    if(fixture.delayTargets)await new Promise(resolve=>fixture.pendingTargets.push(resolve));
    return structuredClone(fixture.targets[id]);
  }
  if(action==='memory_maintain'){
    const expectedKeys=['actor_person_id','password','canonical_memory_id','expected_modified_at','action','zones','reason'].sort();
    if(JSON.stringify(Object.keys(payload).sort())!==JSON.stringify(expectedKeys))throw new Error('unexpected_maintenance_fields');
    if(!['PID_explicit_admin','PID_other_core_admin'].includes(payload.actor_person_id))throw new Error('explicit_admin_required');
    if(payload.password!=='secret-not-for-display')throw new Error('password_required_each_time');
    if(fixture.delayWrites)await new Promise(resolve=>fixture.pendingWrites.push(resolve));
    if(fixture.failure==='reauth')throw new Error('xingshi.formal_memory_maintenance_reauth_failed');
    if(fixture.failure==='conflict')throw new Error('xingshi.formal_memory_maintenance_conflict');
    if(payload.expected_modified_at!==fixture.targets[id].modified_at)throw new Error('xingshi.formal_memory_maintenance_conflict');
    const target=fixture.targets[id];
    target.modified_at='2026-09-01T00:00:'+String(++fixture.tick).padStart(2,'0')+'Z';
    if(payload.action==='update')target.zones=structuredClone(payload.zones);
    else target.zones={...target.zones,body_parts:[{kind:'human_maintenance_tombstone',reason:payload.reason}],relations:[],memory_status:{state:'damaged',objective_report:{kind:'human_error_replacement'}}};
    if(fixture.failure==='timeout')throw new Error('xingshi.desktop_host_timeout');
    return {target:structuredClone(target),receipt:{action:payload.action}};
  }
  throw new Error('unexpected_action');
}
"""


def authorize(page, reason="test reason", actor="PID_explicit_admin") -> None:
    prompt = page.locator("dialog.small[open]")
    expect(prompt.locator("[data-save-password]")).to_have_value("")
    expect(prompt.locator("[data-save-actor]")).to_have_value(actor)
    expect(prompt.locator("[data-save-actor]")).to_have_attribute("readonly", "")
    prompt.locator("[data-save-reason]").fill(reason)
    prompt.locator("[data-save-password]").fill("secret-not-for-display")
    prompt.locator("[data-save-confirm]").click()
    expect(prompt).to_have_count(0)


def run() -> None:
    with sync_playwright() as playwright:
        browser = playwright.chromium.launch(
            headless=True, executable_path=os.environ.get("YICHEN_BROWSER_EXECUTABLE") or None
        )
        page = browser.new_page(viewport={"width": 1200, "height": 720})
        errors = []
        page.on("pageerror", lambda error: errors.append(str(error)))
        page.set_content('<main id="app"></main>')
        page.add_style_tag(content="\n".join((UI / name).read_text(encoding="utf-8") for name in (
            "shell.css", "components.css", "canvas.css", "table-fields.css", "xingshi.css", "v3.css", "responsive.css")))
        page.add_script_tag(content=SETUP)
        for name in ("pagination.js", "table-fields.js", "formal-tables.js", "formal-table-dialogs.js", "formal-memory.js"):
            page.add_script_tag(content=(UI / name).read_text(encoding="utf-8"))
        page.evaluate("window.defaultAuthorization=null;void requestProtectedSave('Other protected save').then(value=>window.defaultAuthorization=value)")
        expect(page.locator("[data-save-actor]")).to_have_count(0)
        page.locator("[data-save-reason]").fill("unchanged default")
        page.locator("[data-save-password]").fill("other-password")
        page.locator("[data-save-confirm]").click()
        assert page.evaluate("Object.keys(defaultAuthorization).sort()") == ["password", "reason"]
        page.evaluate("loadFormalMemoryTable()")
        assert page.evaluate("fixture.calls[0].payload.dataset") == "formal_memory_dialogue"
        expect(page.get_by_role("tab", name="对话记忆")).to_have_attribute("aria-selected", "true")
        expect(page.locator("tbody tr").first).to_contain_text("Alice")
        expect(page.locator("tbody tr").first).to_contain_text("Hello from dialogue")
        assert page.locator("[data-page-size] option").all_text_contents() == ["1", "5", "10", "20", "50"]
        assert page.evaluate("normalizePageState({page:1,pageSize:100},200).pageSize") == 100
        page.locator("[data-page-size]").select_option("50")
        expect(page.locator("[data-memory-index]")).to_have_count(50)
        page.get_by_role("tab", name="全量记忆").click()
        expect(page.get_by_role("tab", name="全量记忆")).to_have_attribute("aria-selected", "true")
        assert page.evaluate("fixture.calls.at(-1).payload.dataset") == "formal_memory"
        page.get_by_role("tab", name="对话记忆").click()
        page.evaluate("fixture.delayTargets=true")
        page.locator("[data-memory-index]").first.click()
        page.locator("[data-memory-close]").click()
        page.evaluate("fixture.delayTargets=false")
        page.locator("[data-memory-index]").nth(1).click()
        expect(page.locator("[data-memory-raw]")).to_contain_text('"canonical_memory_id": "memory-1"')
        page.evaluate("fixture.pendingTargets.shift()()")
        expect(page.locator("[data-memory-raw]")).to_contain_text('"canonical_memory_id": "memory-1"')
        page.locator("[data-memory-close]").click()
        page.locator("[data-memory-index]").first.click()
        dialog = page.locator("dialog.formalMemoryDialog[open]")
        expect(dialog.locator("[data-x-memory-type]")).to_have_value("human_message.text")
        assert page.locator("#formalMemoryEditor").count() == 0
        queries = page.evaluate("fixture.calls.filter(c=>c.action==='business_query').length")
        assert page.evaluate("activeRefreshController.run()") is False
        assert page.evaluate("fixture.calls.filter(c=>c.action==='business_query').length") == queries
        page.evaluate("document.querySelector('[data-memory-view=all]').onclick()")
        expect(dialog).to_be_visible()
        expect(page.get_by_role("tab", name="对话记忆")).to_have_attribute("aria-selected", "true")
        dialog.get_by_text("完整记录", exact=True).click()
        expect(dialog.locator("[data-memory-raw]")).to_contain_text("Full text <script>not executable</script>")
        assert page.evaluate("document.querySelector('.formalMemoryDialogBody').scrollHeight>document.querySelector('.formalMemoryDialogBody').clientHeight")
        for width, height in ((1200, 720), (390, 500)):
            page.set_viewport_size({"width": width, "height": height})
            bounds = dialog.evaluate("node=>{const r=node.getBoundingClientRect();return [r.top,r.bottom,r.left,r.right]}")
            assert 0 <= bounds[0] < bounds[1] <= height
            assert 0 <= bounds[2] < bounds[3] <= width
        page.set_viewport_size({"width": 1200, "height": 720})
        expect(dialog.locator("[data-memory-actor]")).to_have_count(0)
        assert "当前核心管理员人物 ID" not in dialog.inner_text()
        dialog.locator("[data-x-memory-type]").fill("human_message.draft")
        dialog.locator('[data-x-memory-path="activity_scope"]').fill("draft-scope")
        page.evaluate("fixture.failure='reauth'")
        dialog.locator("[data-memory-update]").click()
        prompt = page.locator("dialog.small[open]")
        expect(prompt.locator("[data-save-actor]")).to_have_value("PID_explicit_admin")
        assert "root" not in prompt.inner_text()
        prompt.locator("[data-save-confirm]").click()
        expect(prompt.locator("[data-save-state]")).to_contain_text("请填写保存原因和密码")
        assert page.evaluate("fixture.calls.filter(c=>c.action==='memory_maintain').length") == 0
        authorize(page)
        expect(dialog.locator("[data-memory-state]")).to_contain_text("身份或保存内容验证未通过")
        expect(dialog.locator("[data-x-memory-type]")).to_have_value("human_message.draft")
        expect(dialog.locator('[data-x-memory-path="activity_scope"]')).to_have_value("draft-scope")
        assert "secret-not-for-display" not in dialog.inner_text()
        assert page.evaluate("fixture.calls.filter(c=>c.action==='business_query').length") == queries
        dialog.locator("[data-memory-close]").click()
        expect(dialog).to_be_visible()
        expect(dialog.locator("[data-memory-discard]")).to_be_visible()
        page.keyboard.press("Escape")
        expect(dialog).to_be_visible()
        expect(dialog.locator("[data-x-memory-type]")).to_have_value("human_message.draft")
        page.evaluate("fixture.failure='conflict';fixture.targets['memory-0'].modified_at='2026-09-01T00:00:02Z';fixture.tick=2;fixture.targets['memory-0'].zones.body_parts=[{kind:'text',text:'Concurrent immutable body'}]")
        dialog.locator("[data-memory-update]").click()
        expect(page.locator("[data-save-actor]")).to_have_value("PID_explicit_admin")
        expect(page.locator("[data-save-reason]")).to_have_value("test reason")
        authorize(page)
        expect(dialog.locator("[data-memory-state]")).to_contain_text("此条目已被其他操作修改")
        dialog.locator("[data-memory-reload]").click()
        expect(dialog.locator("[data-memory-latest]")).to_contain_text("Concurrent immutable body")
        expect(dialog.locator("[data-x-memory-type]")).to_have_value("human_message.draft")
        dialog.locator("[data-memory-accept-version]").click()
        expect(dialog.locator("[data-x-memory-type]")).to_have_value("human_message.draft")
        page.evaluate("fixture.failure='';fixture.delayWrites=true")
        dialog.locator("[data-memory-update]").click()
        authorize(page)
        expect(dialog.locator("[data-x-memory-type]")).to_be_disabled()
        expect(dialog.locator('[data-x-memory-path="activity_scope"]')).to_be_disabled()
        expect(dialog.locator("[data-memory-close]")).to_be_disabled()
        try:
            dialog.locator("[data-x-memory-type]").fill("racing.unsubmitted", timeout=150)
            raise AssertionError("pending save allowed a new edit")
        except PlaywrightTimeoutError:
            pass
        expect(dialog.locator("[data-x-memory-type]")).to_have_value("human_message.draft")
        page.evaluate("fixture.delayWrites=false;fixture.pendingWrites.shift()()")
        expect(dialog.locator("[data-memory-state]")).to_contain_text("修改已保存并回读确认")
        expect(dialog.locator("[data-x-memory-type]")).to_be_enabled()
        assert page.evaluate("fixture.calls.filter(c=>c.action==='memory_maintain').at(-1).payload.zones.body_parts[0].text") == "Concurrent immutable body"
        dialog.locator("[data-x-memory-type]").fill("human_message.uncertain")
        page.evaluate("fixture.failure='timeout'")
        dialog.locator("[data-memory-update]").click()
        authorize(page)
        expect(dialog.locator("[data-memory-state]")).to_contain_text("提交结果尚未确认")
        expect(dialog.locator("[data-memory-update]")).to_be_disabled()
        expect(dialog.locator("[data-x-memory-type]")).to_have_value("human_message.uncertain")
        dialog.locator("[data-memory-reload]").click()
        expect(dialog.locator("[data-memory-accept-version]")).to_be_visible()
        dialog.locator("[data-memory-accept-version]").click()
        page.evaluate("fixture.failure=''")
        dialog.locator("[data-memory-tombstone]").click()
        expect(page.locator("dialog.small[open]")).to_contain_text("不是物理删除")
        assert "root" not in page.locator("dialog.small[open]").inner_text()
        assert "默认管理员" not in page.locator("dialog.small[open]").inner_text()
        expect(page.locator("[data-save-confirm]")).to_have_text("确认作废")
        page.locator("[data-save-cancel]").click()
        expect(dialog.locator("[data-x-memory-type]")).to_have_value("human_message.uncertain")
        page.evaluate("fixture.actor='PID_other_core_admin'")
        dialog.locator("[data-memory-tombstone]").click()
        # The mock changes its authoritative current actor; real native identity resolution is not tested here.
        authorize(page, "explicit invalidation", actor="PID_other_core_admin")
        expect(dialog.locator("[data-memory-state]")).to_contain_text("记录未物理删除")
        assert page.evaluate("fixture.calls.filter(c=>c.action==='memory_maintain').at(-1).payload.zones") is None
        assert page.evaluate("fixture.calls.filter(c=>c.action==='memory_maintain').every(c=>['PID_explicit_admin','PID_other_core_admin'].includes(c.payload.actor_person_id))")
        assert page.evaluate("fixture.calls.filter(c=>c.action==='memory_maintain').at(-1).payload.actor_person_id") == "PID_other_core_admin"
        dialog.locator("[data-memory-close]").click()
        expect(dialog).to_have_count(0)
        assert not errors, errors
        browser.close()
    print("formal-memory-ui: browser contracts passed; no screenshots or production writes")


if __name__ == "__main__":
    run()
