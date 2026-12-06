from __future__ import annotations

import asyncio
import os
import sys
from pathlib import Path

import pytest

sync_playwright = pytest.importorskip("playwright.sync_api").sync_playwright
ROOT = Path(__file__).resolve().parents[2]
UI = ROOT / "core/beichen_hub/native_ui"
CSS_FILES = (
    "shell.css", "canvas.css", "components.css", "xingshi.css", "chat.css",
    "governance.css", "table-fields.css", "responsive.css", "v3.css",
    "settings-foundation.css", "settings-content.css",
)


@pytest.fixture(autouse=True)
def browser_subprocess_loop(monkeypatch):
    if sys.platform == "win32":
        monkeypatch.setattr(asyncio, "new_event_loop", asyncio.ProactorEventLoop)


def _launch_chromium(playwright):
    options = {"executable_path": os.environ["YICHEN_CHROMIUM_PATH"]} if os.environ.get("YICHEN_CHROMIUM_PATH") else {}
    return playwright.chromium.launch(headless=True, **options)


def migration_ui_page(browser):
    page = browser.new_page(viewport={"width": 1100, "height": 900})
    html = (UI / "index.html").read_text(encoding="utf-8")
    replacements = {
        "NATIVE_UI_STYLES": "\n".join((UI / name).read_text(encoding="utf-8") for name in CSS_FILES),
        "NATIVE_UI_SCRIPTS": "", "TITLE": "Synthetic backup repair UI gate",
        "EMBEDDED": "true", "ASSISTANT_AVATAR_TAG": "", "BRAND": "yichen / 北辰",
        "SURFACE_LABEL": "合成业务界面门", "NAV_LABEL": "北辰中枢设置",
        "NAVIGATION": "", "FLOATING_CHAT": "",
    }
    for key, value in replacements.items():
        html = html.replace("{{" + key + "}}", value)
    page.route("http://127.0.0.1:8765/", lambda route: route.fulfill(content_type="text/html", body='<html><body style="margin:0"><iframe style="border:0;width:100vw;height:100vh" src="/hub?embedded=1&view=persona-runtime"></iframe></body></html>'))
    page.route("**/hub?**", lambda route: route.fulfill(content_type="text/html", body=html))
    page.route("**/api/module01/settings", lambda route: route.fulfill(json={}))
    page.goto("http://127.0.0.1:8765/")
    frame = page.frames[1]
    page.evaluate("""()=>{
      window.calls=[];window.governanceReads=[];window.allowActorHint=true;window.deferStatus=false;window.delayed=[];window.references=[];
      window.operation='a'.repeat(64);window.candidateHash='b'.repeat(64);window.proposalId='repair-'+'c'.repeat(64);
      window.proposalStatus='awaiting_confirmation';window.proposalKind='maintenance';window.confirmStatus='unknown';window.hasReceipt=false;
      window.activeScope={person_id:'synthetic-owner-a',personal_workspace_id:'synthetic-target-workspace-with-a-long-isolated-id-123456789',identity_epoch:1,worker_generation:1};
      window.snapshot=()=>({schema_version:1,proposal_id:proposalId,kind:proposalKind,status:proposalStatus,
        confirmation_required:proposalStatus==='awaiting_confirmation',candidate_sha256:candidateHash,
        candidate:{owner_request:{canonical_memory_id:'synthetic-memory',expected_revision:7,action:'update',
          actor_person_id:activeScope.person_id,reason:'Synthetic frozen reason',zones:{cognition:'<script>not executable</script>'}},
          source_refs:[{reference_id:'reference-'+'d'.repeat(64),material_id:'original-pg',record_index:3}]},
        receipt:hasReceipt?{disposition:'restored',restore_attempt_id:'synthetic-attempt'}:null});
      window.publishScope=scope=>{
        activeScope=scope;
        const child=document.querySelector('iframe').contentWindow;
        child.postMessage({source:'yichen.desktop.xingshi_formal',version:1,ready:true,display_scope:scope},location.origin);
        child.postMessage({source:'yichen.desktop.governance',version:1,ready:true},location.origin);
      };
      window.addEventListener('message',event=>{
        const request=event.data,child=document.querySelector('iframe').contentWindow;
        if(event.source!==child||event.origin!==location.origin)return;
        if(request?.source==='yichen.beichen.governance'&&request.action==='tool_approval_settings'){
          governanceReads.push({action:request.action,payload:request.payload});
          const ok=allowActorHint&&Object.keys(request.payload).length===0;
          const result={enabled:false,protected_actor_hint:{schema_version:1,actor_person_id:activeScope.person_id,reauth_available:true}};
          child.postMessage({source:'yichen.desktop.governance',version:1,request_id:request.request_id,ok,
            ...(ok?{result}:{error_code:'beichen.governance.fixture_rejected'})},location.origin);
          return;
        }
        if(request?.source!=='yichen.beichen.xingshi_formal')return;
        calls.push({action:request.action,payload:request.payload});
        const respond=(result,error)=>child.postMessage({source:'yichen.desktop.xingshi_formal',version:1,request_id:request.request_id,ok:!error,...(error?{error_code:error}:{result})},location.origin);
        if(request.action==='backup_reference_open'){
          const reference={reference_id:'reference-'+'d'.repeat(64),package_id:'synthetic-package',inventory_sha256:'e'.repeat(64),
            material_count:3,material_bytes:1024,opened_at_unix_ms:1000,expires_at_unix_ms:2000};
          references=[reference];respond({reference,opened_read_only:true,target_writes:false});
        }else if(request.action==='backup_reference'){
          if(request.payload.action==='list')respond({references});
          else if(request.payload.action==='close'){
            references=references.filter(value=>value.reference_id!==request.payload.reference_id);
            proposalStatus='source_closed';respond({closed:true,cleanup_complete:true});
          }else respond(null,'xingshi.backup.invalid_request');
        }else if(request.action==='repair_proposals'){
          const value=snapshot();respond({proposals:[{proposal_id:value.proposal_id,kind:value.kind,status:value.status,candidate_sha256:value.candidate_sha256}]});
        }else if(request.action==='repair_owner'&&request.payload.action==='proposal_status'){
          const value=snapshot();if(deferStatus)delayed.push(()=>respond(value));else respond(value);
        }else if(request.action==='repair_confirm'){
          proposalStatus=confirmStatus;respond(snapshot());
        }else if(request.action==='migration_status'){
          respond({operation_id:operation,kind:'import',phase:'pending_continuation',completed:false,receipt:null});
        }else if(request.action==='migration_export'){
          respond({operation_id:operation,kind:'export',phase:'registered',completed:false});
        }else respond(null,'xingshi.migration.unexpected_synthetic_action');
      });
    }""")
    shared = (UI / "shared.js").read_text(encoding="utf-8")
    for key, value in {"PATH": "/hub", "EMBEDDED": "true", "ASSISTANT_NAME_JSON": '"北辰"', "ASSISTANT_AVATAR_ATTR_JSON": '""'}.items():
        shared = shared.replace("{{" + key + "}}", value)
    frame.add_script_tag(content=shared)
    for name in ("settings-primitives.js", "navigation.js", "bridges.js", "formal-tables.js", "persona.js", "persona-runtime.js"):
        frame.add_script_tag(content=(UI / name).read_text(encoding="utf-8"))
    frame.evaluate("initV3Navigation();mountV3PageFrame();")
    page.evaluate("publishScope(activeScope)")
    frame.wait_for_function("xingshiFormalDisplayScope?.person_id==='synthetic-owner-a'")
    frame.evaluate("loadModule01RuntimeSettings(document.getElementById('app'))")
    frame.wait_for_function("!xingshiMigrationUi.busy")
    return page, frame


def test_backup_reference_ui_uses_original_confirmation_and_never_fakes_receipt(tmp_path):
    with sync_playwright() as playwright:
        browser = _launch_chromium(playwright)
        try:
            page, frame = migration_ui_page(browser)
            page.evaluate("allowActorHint=false")
            result = frame.evaluate("""async()=>{
              const get=id=>document.getElementById('xingshiMigration'+id),check=(ok,message)=>{if(!ok)throw Error(message)};
              await get('Import').onclick();
              check(parent.calls.filter(call=>call.action==='backup_reference_open').length===1,'reference did not use native opener');
              check(!parent.calls.some(call=>['migration_import','migration_confirm','repair_confirm'].includes(call.action)),'open applied data');
              check(get('State').textContent.includes('未导入或替换'),'read-only result not shown');
              get('ProposalSelect').value=parent.proposalId;await get('Review').onclick();
              check(!get('Confirmation').hidden&&get('Confirm').disabled,'confirmation bypass');
              const before=parent.calls.length;await get('Confirm').onclick();check(before===parent.calls.length,'unchecked effect');
              check(!get('Candidate').querySelector('script')&&get('Candidate').textContent.includes('<script>'),'candidate data executed');
              check(!get('Password')&&!get('Resume')&&!get('Settings').textContent.includes('确认整代替换'),'retired default import visible');
              get('ScopeConfirmed').checked=true;get('ScopeConfirmed').onchange();
              window.confirming=get('Confirm').onclick();
              return {referenceReadOnly:true,reviewRequired:true,retiredImportHidden:true};
            }""")
            assert all(result.values())
            frame.wait_for_function("document.querySelector('[data-save-state]')?.textContent.includes('fixture_rejected')")
            assert frame.locator("dialog [data-save-confirm]").is_disabled()
            assert page.evaluate("calls.filter(call=>call.action==='repair_confirm').length") == 0
            frame.locator("dialog [data-save-cancel]").click()
            frame.wait_for_function("!xingshiMigrationUi.busy")
            page.evaluate("allowActorHint=true")
            frame.locator("#xingshiMigrationScopeConfirmed").check()
            frame.evaluate("window.confirming=document.getElementById('xingshiMigrationConfirm').onclick(); void 0")
            frame.locator("dialog [data-save-password]").fill("synthetic-only-secret")
            frame.locator("dialog [data-save-confirm]").click()
            frame.evaluate("confirming")
            assert page.evaluate("governanceReads") == [{"action": "tool_approval_settings", "payload": {}}] * 2
            frame.evaluate("""async()=>{
              const get=id=>document.getElementById('xingshiMigration'+id),check=(ok,message)=>{if(!ok)throw Error(message)};
              const confirms=parent.calls.filter(call=>call.action==='repair_confirm'),value=confirms[0].payload;
              check(confirms.length===1&&value.proposal_id===parent.proposalId&&value.candidate_sha256===parent.candidateHash,'frozen candidate changed');
              check(value.password==='synthetic-only-secret'&&value.actor_person_id===parent.activeScope.person_id,'original authorization not forwarded');
              check(Object.keys(value).sort().join(',')==='actor_person_id,candidate_sha256,password,proposal_id','model authority or new preimage crossed confirmation');
              check(!document.querySelector('[data-save-password]')&&!Object.values(sessionStorage).some(value=>value.includes('secret')),'password retained');
              check(get('ProposalState').textContent.includes('不会自动重做')&&get('Confirm').disabled,'unknown offered retry');
              await get('Confirm').onclick();check(parent.calls.filter(call=>call.action==='repair_confirm').length===1,'unknown replayed');
              parent.proposalStatus='completed';parent.hasReceipt=false;await get('Review').onclick();
              check(get('ProposalState').textContent.includes('不会自动重做')&&!get('ProposalState').textContent.includes('原回执已确认'),'boolean completion trusted');
            }""")
            for width, height in ((1100, 900), (390, 844)):
                page.set_viewport_size({"width": width, "height": height})
                frame.locator("#xingshiMigrationSettings").scroll_into_view_if_needed()
                page.screenshot(path=str(tmp_path / f"backup-reference-native-css-mock-{width}.png"))
                overflow = frame.evaluate("""()=>{
                  const section=document.getElementById('xingshiMigrationSettings');
                  return [...section.querySelectorAll('button,input,dd,p,.mini')].filter(node=>node.getClientRects().length)
                    .filter(node=>node.getBoundingClientRect().right>innerWidth+1||node.getBoundingClientRect().left< -1)
                    .map(node=>({id:node.id||node.tagName,right:node.getBoundingClientRect().right,viewport:innerWidth}));
                }""")
                assert overflow == [], overflow
        finally:
            browser.close()


def test_backup_repair_scope_change_aborts_secret_dialog_and_ignores_old_replies():
    with sync_playwright() as playwright:
        browser = _launch_chromium(playwright)
        try:
            page, frame = migration_ui_page(browser)
            frame.evaluate("""async()=>{
              const get=id=>document.getElementById('xingshiMigration'+id);
              await get('Import').onclick();get('ProposalSelect').value=parent.proposalId;await get('Review').onclick();
              window.oldConfirm=get('Confirm').onclick;
              get('ScopeConfirmed').checked=true;get('ScopeConfirmed').onchange();window.oldConfirmation=get('Confirm').onclick();
            }""")
            frame.locator("dialog [data-save-password]").fill("synthetic-dom-secret")
            page.evaluate("""()=>{
              proposalId='repair-'+'f'.repeat(64);candidateHash='1'.repeat(64);
              publishScope({person_id:'synthetic-owner-b',personal_workspace_id:'synthetic-target-b',identity_epoch:2,worker_generation:2});
            }""")
            frame.wait_for_function("document.getElementById('xingshiMigrationConfirmation').hidden&&!xingshiMigrationUi.busy")
            frame.evaluate("oldConfirmation")
            frame.evaluate("""async()=>{
              const get=id=>document.getElementById('xingshiMigration'+id);
              if(document.querySelector('[data-save-password]')||get('ScopeConfirmed').checked)throw Error('old scope confirmation survived');
              const count=parent.calls.length;await oldConfirm();if(parent.calls.length!==count)throw Error('old handler reused candidate');
              if(parent.calls.some(call=>call.action==='repair_confirm')||Object.values(sessionStorage).some(value=>value.includes('secret')))throw Error('scope change leaked authority');
              get('ProposalSelect').value=parent.proposalId;parent.deferStatus=true;window.oldReview=get('Review').onclick();
            }""")
            page.wait_for_function("delayed.length===1")
            page.evaluate("""()=>{
              deferStatus=false;proposalId='repair-'+'2'.repeat(64);candidateHash='3'.repeat(64);
              publishScope({person_id:'synthetic-owner-a',personal_workspace_id:'synthetic-target-workspace-with-a-long-isolated-id-123456789',identity_epoch:3,worker_generation:3});
            }""")
            frame.wait_for_function("!xingshiMigrationUi.busy&&xingshiMigrationUi.scope.fence.includes('synthetic-owner-a')")
            page.evaluate("delayed.shift()()")
            frame.evaluate("oldReview")
            assert frame.evaluate("!xingshiMigrationUi.proposal&&document.getElementById('xingshiMigrationCandidate').textContent===''")
            frame.evaluate("""async()=>{
              const get=id=>document.getElementById('xingshiMigration'+id);
              get('ProposalSelect').value=parent.proposalId;await get('Review').onclick();
              if(xingshiMigrationUi.proposal.candidate_sha256!==parent.candidateHash||get('ScopeConfirmed').checked)throw Error('new scope candidate not isolated');
              await loadModule01RuntimeSettings(document.getElementById('app'));
              if(get('ScopeConfirmed').checked||document.querySelector('[data-save-password]'))throw Error('rebind restored authorization');
            }""")
        finally:
            browser.close()


def test_reference_close_invalidates_proposal_and_original_error_receipts_remain_explicit(tmp_path):
    with sync_playwright() as playwright:
        browser = _launch_chromium(playwright)
        try:
            page, frame = migration_ui_page(browser)
            frame.evaluate("""async()=>{
              const get=id=>document.getElementById('xingshiMigration'+id),check=(ok,message)=>{if(!ok)throw Error(message)};
              await get('Import').onclick();
              get('ProposalSelect').value=parent.proposalId;await get('Review').onclick();
              await get('Close').onclick();
              check(parent.references.length===0&&!xingshiMigrationUi.proposal&&get('State').textContent.includes('未确认提案已失效'),'source close kept approval');
              get('ProposalSelect').value=parent.proposalId;await get('Review').onclick();
              check(get('ProposalState').textContent.includes('原本已关闭')&&get('Confirmation').hidden,'closed source remained applicable');
              parent.proposalKind='restore';parent.hasReceipt=true;
              for(const [status,label] of [['row_error','此行未恢复'],['rebuild_required','原 owner 重建'],['unknown','不会自动重做']]){
                parent.proposalStatus=status;await get('Review').onclick();
                check(get('ProposalState').textContent.includes(label)&&get('Confirm').disabled,'owner error claimed completion');
              }
              parent.proposalStatus='completed';await get('Review').onclick();check(get('ProposalState').textContent.includes('原回执已确认'),'original receipt not displayed');
              xingshiMigrationUi.operation=parent.operation;await get('Refresh').onclick();
              check(get('State').textContent.includes('旧迁移仅保留状态与回执'),'legacy history defaulted to import');
              check(!parent.calls.some(call=>['migration_import','migration_confirm','repair_confirm'].includes(call.action)),'read/status path had effects');
            }""")
            for width, height in ((1100, 900), (390, 844)):
                page.set_viewport_size({"width": width, "height": height})
                frame.locator("#xingshiMigrationSettings").scroll_into_view_if_needed()
                page.screenshot(path=str(tmp_path / f"backup-owner-receipt-mock-{width}.png"))
                assert frame.evaluate("""()=>[...document.getElementById('xingshiMigrationSettings').querySelectorAll('.status,.mini,a,button')]
                  .filter(node=>node.getClientRects().length).every(node=>node.getBoundingClientRect().right<=innerWidth+1)""")
        finally:
            browser.close()


def test_migration_proposal_url_only_reads_original_governance_record_and_all_static_content():
    with sync_playwright() as playwright:
        browser = _launch_chromium(playwright)
        try:
            page, frame = migration_ui_page(browser)
            page.route("**/api/hub/settings", lambda route: route.fulfill(json={"persona": {"work_modes": []}}))
            # Match native_frontend's real shared-helper assembly before governance.
            frame.add_script_tag(content=(UI / "pagination.js").read_text(encoding="utf-8"))
            frame.add_script_tag(content=(UI / "governance.js").read_text(encoding="utf-8"))
            page.evaluate("""()=>{
              window.governanceCalls=[];window.proposalId='GVP_'+'e'.repeat(64);
              window.addEventListener('message',event=>{
                const request=event.data,child=document.querySelector('iframe').contentWindow;
                if(event.source!==child||request?.source!=='yichen.beichen.governance')return;
                governanceCalls.push({action:request.action,payload:request.payload});
                let result=request.action==='proposal_list'?{records:[],total:0}:
                  {proposal:{proposal_id:proposalId,kind:'persona_update',state:'pending',votes:[],voters:[],deadline_at_unix_ms:1000},
                   requested_change:{personality:'Current imported personality'},
                   candidate_content:{schema_version:'migration-static-v1',personality:'Current imported personality',
                     work_modes:[{mode_id:1,title:'Imported mode',prompt:'Complete imported prompt'}]}};
                child.postMessage({source:'yichen.desktop.governance',version:1,request_id:request.request_id,ok:true,result},location.origin);
              });
              document.querySelector('iframe').contentWindow.postMessage({source:'yichen.desktop.governance',version:1,ready:true},location.origin);
            }""")
            frame.wait_for_function("beichenGovernanceParentOrigin!==null")
            frame.evaluate("""async()=>{
              history.replaceState(null,'','/governance?v3=xingshi-social-governance&proposal_id='+parent.proposalId);
              v3View='xingshi-social-governance';await loadGovernance();
              const detail=document.querySelector('.governanceDetail');
              if(!detail||detail.classList.contains('hidden')||!detail.textContent.includes(parent.proposalId)
                ||!detail.textContent.includes('Complete imported prompt'))throw Error('original full static proposal not visible');
              if(parent.governanceCalls.some(call=>!['proposal_list','proposal_get'].includes(call.action)))throw Error('URL authorized an action');
              if(parent.governanceCalls.filter(call=>call.action==='proposal_get').some(call=>call.payload.proposal_id!==parent.proposalId))throw Error('URL switched original binding');
              parent.governanceCalls=[];history.replaceState(null,'','/governance?v3=xingshi-social-governance&proposal_id=../../foreign');
              await loadGovernance();
              if(parent.governanceCalls.some(call=>call.action==='proposal_get'))throw Error('invalid URL pointer read a proposal');
            }""")
        finally:
            browser.close()
