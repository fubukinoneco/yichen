from __future__ import annotations

import ast
import json
import re
import subprocess
from pathlib import Path
from urllib.request import Request, urlopen

from core.beichen_hub import (
    BeichenApplication, CapabilityDefinition, CapabilityRegistration,
    LLMCoreMaintenanceConfig,
)
from core.beichen_hub.capabilities.labels import CAPABILITY_DISPLAY_NAMES
from core.beichen_hub.capabilities.yichen_gateway import YichenGatewayCapabilityProvider


ROOT = Path(__file__).resolve().parents[2]
SOURCES = [
    "capabilities/builtins.py", "capabilities/diagnostics.py",
    "capabilities/engineering/provider.py", "capabilities/outbound.py",
    "capabilities/disclosure_directory_provider.py",
    "capabilities/speech.py", "capabilities/yichen_gateway.py",
    "governance/capabilities.py", "xingshi_graph/capabilities.py",
    "xingshi_graph/notebook_capabilities.py", "xingshi_graph/formal_task_capabilities.py",
]


def test_all_owned_provider_definitions_have_chinese_names_and_descriptions():
    found = {}
    for source in SOURCES:
        tree = ast.parse((ROOT / "core/beichen_hub" / source).read_text(encoding="utf-8-sig"))
        for node in ast.walk(tree):
            if not isinstance(node, ast.Call):
                continue
            fields = {item.arg: item.value for item in node.keywords}
            identity, description = fields.get("capability_id"), fields.get("description")
            if isinstance(node.func, ast.Attribute) and node.func.attr == "_cap" and len(node.args) >= 3:
                identity, description = node.args[0], node.args[2]
            if not isinstance(identity, ast.Constant) or not isinstance(identity.value, str):
                continue
            assert identity.value not in found
            found[identity.value] = source
            assert re.search(r"[\u4e00-\u9fff]", CAPABILITY_DISPLAY_NAMES[identity.value])
            prose = "".join(item.value for item in ast.walk(description)
                            if isinstance(item, ast.Constant) and isinstance(item.value, str))
            assert re.search(r"[\u4e00-\u9fff]", prose), identity.value
        for node in ast.walk(tree):
            if isinstance(node, ast.Dict):
                for key, value in zip(node.keys, node.values):
                    if (isinstance(key, ast.Constant) and key.value == "description"
                            and isinstance(value, ast.Constant) and isinstance(value.value, str)):
                        assert re.search(r"[\u4e00-\u9fff]", value.value), (source, value.lineno)
    from core.beichen_hub.sequence_protocol.package_capabilities import SequencePackageCapabilityProvider
    from core.beichen_hub.capabilities.backup_repair import BackupRepairCapabilityProvider
    for registration in (*SequencePackageCapabilityProvider(None).load(),
                         *BackupRepairCapabilityProvider(_NoRemoteCalls()).load()):
        identifier = registration.definition.capability_id
        assert identifier not in found
        assert re.search(r"[\u4e00-\u9fff]", CAPABILITY_DISPLAY_NAMES[identifier])
        assert re.search(r"[\u4e00-\u9fff]", registration.definition.description)
        found[identifier] = "dynamic_owned_provider"
    assert set(found) == set(CAPABILITY_DISPLAY_NAMES)


class _NoRemoteCalls:
    def request(self, *args, **kwargs):
        raise AssertionError("Viewing the local tree must not scan the remote registry")


class _MutableProvider:
    provider_id = "test.sequence.mutable"
    revision = 1

    def load(self):
        return tuple(CapabilityRegistration(
            definition=CapabilityDefinition(
                capability_id=f"test.sequence.v{self.revision}.item{index}",
                llm_name=f"test_sequence_{self.revision}_{index}",
                description=f"动态能力 {self.revision} / {index}",
            ), handler=self,
        ) for index in range(25))

    def execute(self, arguments, context):
        return arguments


def test_sequence_http_refresh_and_paged_tree_use_current_registry(tmp_path):
    from .sequence_package_fixtures import empty_core_config
    provider = _MutableProvider()
    app = BeichenApplication(
        project_root=tmp_path,
        core_config_dir=empty_core_config(tmp_path),
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
        additional_capability_providers=(YichenGatewayCapabilityProvider(_NoRemoteCalls()), provider),
    )
    frontend = app.create_native_frontend(port=0, access_token="a" * 64)
    app.start()
    frontend.start()
    try:
        def read():
            with urlopen(Request(frontend.url + "/api/sequence", headers={"X-Yichen-Embed-Token": "a" * 64}), timeout=10) as response:
                assert response.headers["Cache-Control"] == "no-store"
                return json.load(response)
        first = read()
        registry = first["tool_system"]["registry"]
        assert len(registry["tools"]) == registry["registered_capabilities"]
        entry = next(item for item in registry["tools"] if item["capability_id"] == "beichen.yichen.current_capabilities")
        assert entry["display_name"] == "查看易辰能力注册表"
        assert entry["llm_name"] == "yichen_current_capabilities"
        assert entry["capability_id"] in registry["d0_capability_ids"]
        provider.revision = 2
        app.capability_registry.reload()
        second = read()
        refreshed = second["tool_system"]["registry"]
        assert refreshed["generation"] > registry["generation"]
        assert sum(item["capability_id"].startswith("test.sequence.v2.") for item in refreshed["tools"]) == 25
        assert not any(item["capability_id"].startswith("test.sequence.v1.") for item in refreshed["tools"])
    finally:
        frontend.stop()
        app.stop()

    script = tmp_path / "sequence-refresh.cjs"
    script.write_text(
        "const snapshots=" + json.dumps([first, second], ensure_ascii=False) + ";\n"
        + """
const assert=require('node:assert/strict');
const location={search:'',hash:''};
let reads=0, refresh, v3View='sequence-home';
const sequencePackageReadyScope=async()=>'', sequencePackageScopeCurrent=()=>true;
const embedded=false, DEFAULT_PAGE_SIZE=20, elements=new Map(), pagers=new Map();
const escapeHtml=value=>String(value??''), app={innerHTML:''};
const byId=id=>{
  if(!elements.has(id)) elements.set(id,{innerHTML:'',textContent:'',value:'',querySelectorAll(selector){
    if(selector!=='[data-sequence-node-pager]') return [];
    return [...this.innerHTML.matchAll(/data-sequence-node-pager="([^"]+)"/g)].map(match=>({dataset:{sequenceNodePager:match[1]}}));
  }});
  return elements.get(id);
};
const api=async path=>path==='/api/sequence'?snapshots[reads++]:{state:'available',content:''};
const refreshToolbarMarkup=()=>'', mountV3PageFrame=()=>{};
const createRefreshController=options=>({bind(){refresh=options.refresh;}});
const normalizePageState=(state,total)=>({page:Math.max(1,Math.min(state.page,Math.ceil(total/state.pageSize)||1)),pageSize:state.pageSize});
const renderPager=(host,state,total,callback)=>pagers.set(host.dataset?.sequenceNodePager||'root',{state,total,callback});
"""
        + (ROOT / "core/beichen_hub/native_ui/standard-guidance.js").read_text(encoding="utf-8")
        + (ROOT / "core/beichen_hub/native_ui/sequence.js").read_text(encoding="utf-8")
        + """
(async()=>{
  await loadSequence();
  assert.equal(reads,1);
  const roots=buildSequenceCapabilityTree(snapshots[0]);
  const all=node=>[...node.tools,...node.children.flatMap(all)];
  assert.equal(roots.flatMap(all).length,sequenceTools(snapshots[0]).length);
  assert.equal(buildSequenceCapabilityTree(snapshots[0],'查看易辰能力注册表').flatMap(all)[0].llm_name,'yichen_current_capabilities');
  assert.equal(buildSequenceCapabilityTree(snapshots[0],'yichen_current_capabilities').flatMap(all)[0].display_name,'查看易辰能力注册表');
  const nodes=node=>[node,...node.children.flatMap(nodes)];
  const node=roots.flatMap(nodes).find(item=>item.tools.some(tool=>tool.capability_id==='test.sequence.v1.item24'));
  const target=node.tools.findIndex(item=>item.capability_id==='test.sequence.v1.item24');
  const pager=pagers.get(node.id);
  assert(pager&&pager.total>20);
  pager.callback({page:Math.floor(target/20)+1,pageSize:20});
  assert(byId('sequenceToolTree').innerHTML.includes('test_sequence_1_24'));
  await refresh();
  assert.equal(reads,2);
  const latest=buildSequenceCapabilityTree(snapshots[1]).flatMap(all);
  assert.equal(latest.filter(item=>item.capability_id.startsWith('test.sequence.v2.')).length,25);
  assert(!latest.some(item=>item.capability_id.startsWith('test.sequence.v1.')));
})().catch(error=>{console.error(error);process.exitCode=1;});
""", encoding="utf-8",
    )
    subprocess.run(["node", str(script)], check=True, capture_output=True, text=True)
