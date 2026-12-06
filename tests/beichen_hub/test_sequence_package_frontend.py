from __future__ import annotations

import json
import subprocess
from pathlib import Path
from urllib.error import HTTPError
from urllib.request import Request, urlopen

import pytest

from core.beichen_hub import BeichenApplication, LLMCoreMaintenanceConfig
from core.beichen_hub.sequence_protocol.package_archive import read_archive
from .sequence_package_fixtures import empty_core_config
from .test_sequence_complete_package import save_complete


TOKEN = "a" * 64


def request(url, payload=None, token=TOKEN):
    headers = {"X-Yichen-Embed-Token": token}
    if payload is not None: headers["Content-Type"] = "application/json"
    return urlopen(Request(url, data=None if payload is None else json.dumps(payload).encode("utf-8"), headers=headers), timeout=10)


def test_real_local_http_export_candidates_protocols_tools_and_no_human_import(tmp_path):
    app = BeichenApplication(project_root=tmp_path, core_config_dir=empty_core_config(tmp_path),
                             maintenance_config=LLMCoreMaintenanceConfig(enabled=False))
    frontend = app.create_native_frontend(port=0, access_token=TOKEN)
    app.start()
    frontend.start()
    try:
        html = frontend._page("/sequence/details")
        start = html.index("<script>") + len("<script>")
        end = html.index("</script>", start)
        bundle = tmp_path / "actual-sequence-bundle.js"
        bundle.write_text(html[start:end], encoding="utf-8")
        subprocess.run(["node", "--check", str(bundle)], check=True, capture_output=True, text=True)
        _, candidate = save_complete(app.sequence_protocol_author.store)
        count = app.capability_registry.health()["registered_capabilities"]
        with request(frontend.url + "/api/sequence") as response:
            view = json.load(response)
        assert any(item["candidate_id"] == candidate.name for item in view["package_candidates"])
        assert {"beichen.sequence.import_package", "beichen.sequence.export_package"}.issubset({item["capability_id"] for item in view["tool_system"]["registry"]["tools"]})
        for kind, identifier in (("candidate", candidate.name), ("protocol", "beichen.sequence.authoring_guide"), ("tool", "beichen.sequence.import_package")):
            with request(frontend.url + "/api/sequence/packages/export", {"kind": kind, "id": identifier}) as response:
                result = json.load(response)
            assert not result["execution_allowed"] and not result["runtime_dependencies_verified"]
            with request(frontend.url + result["content_url"]) as response:
                assert response.headers["Content-Type"] == "application/zip"
                assert response.headers["Cache-Control"] == "no-store"
                assert response.headers["X-Content-Type-Options"] == "nosniff"
                files = read_archive(response.read())
            assert "protocol.json" in files and "portable_manifest.json" in files
            assert "published_manifest.json" not in files
            if kind == "candidate": assert files["materials/skill/bin/owned-helper.exe"].startswith(b"MZ")
            with pytest.raises(HTTPError) as unauthorized:
                request(frontend.url + result["content_url"], token="wrong")
            assert unauthorized.value.code == 401
        assert app.capability_registry.health()["registered_capabilities"] == count
        assert app.sequence_protocol_author.load() == ()
        assert not any(item.protocol_id == "synthetic.complete" for item in app.sequence_protocols.list_protocols())
        for payload in ({"kind": "candidate", "id": "../outside"}, {"kind": "candidate", "id": candidate.name, "path": "ignored"}):
            with pytest.raises(HTTPError) as invalid:
                request(frontend.url + "/api/sequence/packages/export", payload)
            assert invalid.value.code == 400
        with pytest.raises(HTTPError) as retired:
            request(frontend.url + "/api/sequence/uploads", {"path": "not-an-upload"})
        assert retired.value.code == 403
        with pytest.raises(HTTPError) as absent:
            request(frontend.url + "/api/sequence/packages/import", {"attachment_id": "not-an-attachment"})
        assert absent.value.code == 404
    finally:
        frontend.stop()
        app.stop()


def test_package_ui_real_helper_download_and_scope_dom_fences(tmp_path):
    root = Path(__file__).resolve().parents[2] / "core/beichen_hub/native_ui"
    source = (root / "sequence-package.js").read_text(encoding="utf-8")
    harness = tmp_path / "package-ui.cjs"
    harness.write_text("""
const assert=require('node:assert/strict'), vm=require('node:vm');
const source=SOURCE;
function fixture(embedded=false) {
  const handlers={}, elements={}, downloads=[], urls=[], calls=[];
  let resolveApi, resolveBlob;
  const context={embedded, accessToken:'synthetic-token', v3View:'sequence-details', app:{innerHTML:''},
    xingshiFormalDisplayScope:embedded?{person_id:'A',personal_workspace_id:'target',identity_epoch:1,worker_generation:1}:null,
    window:{parent:{}, addEventListener(name,handler){handlers[name]=handler;}},
    byId:id=>elements[id]||null, xingshiFormalWaitForReady:async()=>{},
    jsonBody:value=>({body:JSON.stringify(value)}), sequenceTools:value=>value.tool_system?.registry?.tools||[], sequenceToolName:value=>value.capability_id,
    api:(url,body)=>{calls.push({url,body}); return new Promise(resolve=>resolveApi=resolve);},
    fetch:async(url,options)=>{calls.push({url,options}); return {ok:true, blob:()=>new Promise(resolve=>resolveBlob=resolve)};},
    URL:{createObjectURL:blob=>{urls.push(blob);return 'blob:synthetic';},revokeObjectURL:()=>{}},
    document:{createElement:()=>({click(){downloads.push(this.download);}})}, setTimeout:callback=>callback(), console};
  vm.createContext(context); vm.runInContext(source,context);
  const button={isConnected:true,disabled:false}, status={isConnected:true,textContent:''};
  return {context,handlers,downloads,calls,urls,button,status,
    api:value=>resolveApi(value),blob:value=>resolveBlob(value)};
}
const result={content_url:'/api/sequence/packages/'+'a'.repeat(64),filename:'synthetic.zip',carried_materials_complete:true};
const entry={kind:'candidate',id:'portable_synthetic'};
const tick=()=>new Promise(resolve=>setImmediate(resolve));
(async()=>{
  const positive=fixture();
  const action=positive.context.exportSequencePackage(entry,positive.button,positive.status);
  await tick(); assert(positive.button.disabled); positive.api(result);
  await tick(); positive.blob({bytes:'synthetic'}); await action;
  assert.deepEqual(positive.downloads,['synthetic.zip']);
  assert.equal(positive.calls[1].options.headers['X-Yichen-Embed-Token'],'synthetic-token');
  assert(!positive.button.disabled); assert(positive.status.textContent.includes('已导出'));
  const scoped=fixture(true), stale=scoped.context.exportSequencePackage(entry,scoped.button,scoped.status);
  await tick(); scoped.context.xingshiFormalDisplayScope={person_id:'B',personal_workspace_id:'other',identity_epoch:2,worker_generation:1};
  scoped.handlers['xingshi-formal-display-scope'](); scoped.api(result); await stale;
  assert.equal(scoped.calls.length,1); assert.equal(scoped.downloads.length,0); assert(scoped.context.app.innerHTML.includes('工作区已切换'));
  await scoped.context.exportSequencePackage(entry,scoped.button,scoped.status);
  assert.equal(scoped.calls.length,1);
  const detached=fixture(), pending=detached.context.exportSequencePackage(entry,detached.button,detached.status);
  await tick(); detached.api(result); await tick(); detached.button.isConnected=false;
  detached.blob({bytes:'old'}); await pending; assert.equal(detached.downloads.length,0);
  const entries=positive.context.sequenceDetailEntries({tool_system:{registry:{tools:[{capability_id:'test.tool'}]}},
    protocols:[{protocol_id:'test.protocol',protocol_name:'Protocol'}],interface_catalog:{interfaces:[{kind:'skill',ref_id:'skills/SKILL.md'}]},
    package_candidates:[{candidate_id:'portable_candidate'}]});
  assert.deepEqual(Array.from(entries,item=>item.kind),['tool','protocol','skill','candidate']);
})().catch(error=>{console.error(error);process.exitCode=1;});
""".replace("SOURCE", json.dumps(source)), encoding="utf-8")
    subprocess.run(["node", str(harness)], check=True, capture_output=True, text=True)
