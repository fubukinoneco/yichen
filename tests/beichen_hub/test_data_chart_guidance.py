from __future__ import annotations

from copy import deepcopy
import json
import os
from pathlib import Path
import shutil
import subprocess

from jsonschema import Draft202012Validator
import pytest

from core.beichen_hub.data_chart_toolkit.provider import DataChartCapabilityProvider
from core.beichen_hub.data_chart_toolkit.schema import (
    CHART_TYPES,
    SUPPORTED_TYPES,
    design_input_schema,
    render_input_schema,
)
from core.beichen_hub.sequence_protocol.data_chart_design import data_chart_protocol_provider


ROOT = Path(__file__).resolve().parents[2]
ABILITY = ROOT / "core/beichen_hub/sequence_protocol/data_chart_design"
ASSETS = ROOT / "core/beichen_hub/data_chart_toolkit/assets"
FIXTURES = Path(__file__).with_name("fixtures") / "data_chart"


def _navigate(trigger="explicit_visual_request"):
    return {
        "action": "navigate", "session": "lesson_1", "trigger": trigger,
        "trigger_evidence": "The user asked for a chart.",
        "need": "Compare like-for-like values.", "expected_gain": "See the category differences.",
    }


def _valid(schema, arguments):
    errors = list(Draft202012Validator(schema).iter_errors(arguments))
    assert not errors, "\n".join(error.message for error in errors)


def test_tool_and_ability_expose_the_same_complete_request_contract(tmp_path):
    registrations = DataChartCapabilityProvider(tmp_path).load()
    schemas = {item.definition.capability_id: item.definition.input_schema for item in registrations}
    design = design_input_schema()
    standalone = render_input_schema()
    Draft202012Validator.check_schema(design)
    Draft202012Validator.check_schema(standalone)
    assert schemas["beichen.data_chart.design_stage"] == design
    assert schemas["beichen.data_chart.render"] == standalone
    protocol = data_chart_protocol_provider().load()[0]
    assert protocol.metadata["input_schema"] == design
    assert "beichen.tools.data_chart" in protocol.description
    assert "beichen.data_chart.design_stage" in protocol.description
    assert 'beichen_describe_capability({"name":"beichen.data_chart.design_stage","target_kind":"tool"})' in protocol.nodes[0].description
    assert "tool_capability_not_disclosed" not in protocol.nodes[0].description
    assert "不另调同一阶段工具" in protocol.nodes[0].description
    assert protocol.nodes[0].interface_ref.ref_id == "beichen.data_chart.design_stage"
    _valid(design, {"request": _navigate()})


@pytest.mark.parametrize("missing", ["prior_explanation_refs", "confusion_evidence"])
def test_persistent_confusion_discloses_both_conditional_requirements(missing):
    request = {**_navigate("persistent_confusion"), "prior_explanation_refs": ["earlier explanation"], "confusion_evidence": "Still cannot connect the steps."}
    _valid(design_input_schema(), {"request": request})
    del request[missing]
    assert not Draft202012Validator(design_input_schema()).is_valid({"request": request})


def test_selection_distinguishes_instance_ids_from_leaf_branches_and_multi_roles():
    schema = design_input_schema()
    request = {"action": "select", "session": "lesson_1", "selection": [{"id": "sales_bar", "branch": "bar.general.v2"}]}
    _valid(schema, {"request": request})
    for field, value in (("id", "bar.general.v2"), ("id", "con"), ("branch", "bar")):
        invalid = deepcopy(request)
        invalid["selection"][0][field] = value
        assert not Draft202012Validator(schema).is_valid({"request": invalid})
    request["selection"].append({"id": "sales_pie", "branch": "pie.general.v2"})
    request.update(single_insufficient="Need amount and composition.", pairwise=[{"ids": ["sales_bar", "sales_pie"], "distinction": "Amounts versus proportions."}])
    assert not Draft202012Validator(schema).is_valid({"request": request})
    for index, selection in enumerate(request["selection"]):
        selection.update(object="Sales", angle=f"View {index}", purpose="Compare the selected view.")
    _valid(schema, {"request": request})
    for field in ("single_insufficient", "pairwise"):
        invalid = deepcopy(request)
        del invalid[field]
        assert not Draft202012Validator(schema).is_valid({"request": invalid})
    request["pairwise"] = []
    assert not Draft202012Validator(schema).is_valid({"request": request})


def test_standalone_render_is_self_contained_without_ability_semantics():
    schema = render_input_schema()
    entry = json.loads((ABILITY / "entry.json").read_text(encoding="utf-8"))
    assert [row["type"] for row in entry["navigation"]] == list(SUPPORTED_TYPES)
    for kind in CHART_TYPES:
        fixture = json.loads((FIXTURES / f"{kind}.json").read_text(encoding="utf-8"))
        envelope = {key: fixture[key] for key in ("id", "type", "title", "prototype", "purpose", "limits", "data")}
        assert "semantics" not in envelope
        _valid(schema, {"registration": envelope})
        invalid = deepcopy(envelope)
        del invalid["data"]
        assert not Draft202012Validator(schema).is_valid({"registration": invalid})
    registration = schema["properties"]["registration"]
    assert set(registration["required"]) == {"id", "type", "data"}
    assert set(registration["anyOf"][0]["required"]) == {"id", "type", "title", "prototype", "purpose", "limits", "data"}
    assert len(registration["allOf"]) == 17


@pytest.mark.parametrize("field,limit", [("title", 180), ("prototype", 4000), ("purpose", 4000), ("limits", 4000)])
def test_caption_boundaries_are_shared_without_reducing_other_ability_text(field, limit):
    registration = json.loads((FIXTURES / "bar.json").read_text(encoding="utf-8"))
    registration[field] = "x" * limit
    registration["source"] = "s" * 8000
    _valid(design_input_schema(), {"request": {"action": "submit", "session": "lesson_1", "registrations": [registration]}})
    _valid(render_input_schema(), {"registration": registration})
    registration[field] += "x"
    assert not Draft202012Validator(design_input_schema()).is_valid({"request": {"action": "submit", "session": "lesson_1", "registrations": [registration]}})
    assert not Draft202012Validator(render_input_schema()).is_valid({"registration": registration})


def test_real_dispatch_guidance_inheritance_recovery_and_pinned_enums(tmp_path):
    node = shutil.which("node")
    assert node, "Node is required for the focused no-browser dispatch contract test."
    script = r"""
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import {pathToFileURL} from 'node:url';
const [abilityDir,assetsDir,fixturesDir,dataRoot]=JSON.parse(process.argv[1]);
const {dispatch}=await import(pathToFileURL(path.join(abilityDir,'ability.mjs')));
const {validateEnvelope,normalizeEnvelope,ToolkitError}=await import(pathToFileURL(path.join(assetsDir,'toolkit.mjs')));
const {validateSchema}=await import(pathToFileURL(path.join(assetsDir,'vendor/archify/renderers/shared/validator.mjs')));
const fixture=kind=>JSON.parse(fs.readFileSync(path.join(fixturesDir,kind+'.json'),'utf8'));
const native=kind=>normalizeEnvelope(fixture(kind)).data;
const navigate=(session,extra={})=>dispatch({action:'navigate',session,trigger:'explicit_visual_request',trigger_evidence:'A chart was requested.',need:'Compare compatible data.',expected_gain:'See the difference.',...extra});
const select=(session,selection,extra={})=>dispatch({action:'select',session,selection,...extra});
const submit=(session,registrations,renderImpl)=>dispatch({action:'submit',session,registrations},{renderImpl});
const nav=await navigate('single');
assert.equal(nav.columns[0],'branch');assert.equal(nav.navigation.length,17);assert.equal(new Set(nav.navigation.map(x=>x[0])).size,17);assert(!('forms' in nav));
assert(nav.selection_contract.branch.includes('bar.general.v2'));
await assert.rejects(navigate('confusion',{trigger:'persistent_confusion'}),/prior_explanation_refs/);
await navigate('confusion',{trigger:'persistent_confusion',prior_explanation_refs:['explanation 1'],confusion_evidence:'Still confused.'});
await assert.rejects(select('single',[{id:'class_figure',branch:'class'}]),/unknown branch/);
const selected=await select('single',[{id:'class_figure',branch:'class.general.v2'}]);
assert.deepEqual(selected.forms.map(x=>x.id),['class.general.v2']);
assert(selected.next.includes('180'));assert(selected.next.includes('4000'));assert(selected.next.includes('逐字一致'));
const single=fixture('class');single.id='class_figure';delete single.branch;delete single.type;
let calls=0;
const receipt=await submit('single',[single],async r=>{calls++;assert.equal(r.type,'class');return {png:'outputs/single/class_figure.png'};});
assert.equal(receipt.status,'completed');assert.equal((await submit('single',[single],async()=>{throw Error('must stay cached');})).cached,true);assert.equal(calls,1);

const roleSelections=[{id:'amount',branch:'bar.general.v2',object:'Sales',angle:'Amounts',purpose:'Compare amounts.'},{id:'share',branch:'pie.general.v2',object:'Sales',angle:'Composition',purpose:'See the whole.'}];
const multiExtra={single_insufficient:'Need both magnitude and composition.',pairwise:[{ids:['amount','share'],distinction:'Amounts versus shares.'}]};
await navigate('multi');await select('multi',roleSelections,multiExtra);
const multi=[fixture('bar'),fixture('pie')].map((r,i)=>{r.id=roleSelections[i].id;for(const k of ['branch','type','object','angle','purpose'])delete r[k];return r;});
const bad=structuredClone(multi);bad[0].purpose='Compare amounts. ';
await assert.rejects(submit('multi',bad,async()=>{throw Error('not reached');}),/selected role changed/);
await submit('multi',multi,async r=>{assert.equal(r.purpose,roleSelections.find(x=>x.id===r.id).purpose);return {png:'outputs/multi/'+r.id+'.png'};});
await navigate('three');
const three=[...roleSelections,{id:'trend',branch:'line.general.v2',object:'Sales',angle:'Trend',purpose:'Trace change.'}];
await assert.rejects(select('three',three,multiExtra),/every selected pair exactly once/);

await navigate('partial');await select('partial',roleSelections,multiExtra);
const rendered=[];
let fail=true;
const partialRender=async r=>{rendered.push(r.id);if(r.id==='share'&&fail)throw new ToolkitError('native/schema','I:\\private-host-path',{diagnostics:[{message:'I:\\private-host-path'}]});return {png:'outputs/partial/'+r.id+'.png'};};
const partial=await submit('partial',multi,partialRender);
assert.equal(partial.status,'failed');assert.deepEqual(partial.completed.map(x=>x.id),['amount']);assert.equal(partial.error.code,'native/schema');assert(!JSON.stringify(partial.error).includes('private-host-path'));assert(!('details' in partial.error));
const changedSuccess=structuredClone(multi);changedSuccess[0].title+=' changed';
await assert.rejects(submit('partial',changedSuccess,partialRender),/cannot change a completed figure/);
fail=false;const repaired=structuredClone(multi);repaired[1].title+=' repaired';
assert.equal((await submit('partial',repaired,partialRender)).status,'completed');assert.deepEqual(rendered,['amount','share','share']);

const safeCodes=['render/timeout','render/size','render/geometry','render/browser','render/blank-pixels','input/text','graph/cycle','chart/denominator','native/schema','runtime/renderer','output/exists','audit/native-meter','safety/path-escape'];
const unknownCodes=['render/unknown','render/browser\nprivate-host-path','render/I:\\private-host-path','unknown/private-host-path','private-host-path',undefined,42,{path:'private-host-path'}];
for(const [index,code] of [...safeCodes,...unknownCodes].entries()){
  const session='failure_'+index;
  await navigate(session);await select(session,[{id:'bar',branch:'bar.general.v2'}]);
  const failed=await submit(session,[fixture('bar')],async()=>{throw Object.assign(new Error('I:\\private-host-path'),{code,details:{diagnostics:[{message:'I:\\private-host-path'}]}});});
  assert.equal(failed.status,'failed');assert.deepEqual(failed.completed,[]);
  assert.equal(failed.error.code,index<safeCodes.length?code:'render_failed');
  assert.deepEqual(Object.keys(failed.error).sort(),['code','id','message']);assert.equal(failed.error.id,'bar');
  assert(!JSON.stringify(failed).includes('private-host-path'));
  const saved=JSON.parse(fs.readFileSync(path.join(dataRoot,'sessions',session+'.json'),'utf8'));
  assert.deepEqual(saved.failure,failed.error);assert(!JSON.stringify(saved).includes('private-host-path'));
}
const uncertainPath=path.join(dataRoot,'sessions','multi.json');const uncertain=JSON.parse(fs.readFileSync(uncertainPath,'utf8'));uncertain.stage='rendering';fs.writeFileSync(uncertainPath,JSON.stringify(uncertain));
await assert.rejects(submit('multi',multi,async()=>{throw Error('must not replay');}),/no blind replay/);

await navigate('bounds');await select('bounds',[{id:'bar',branch:'bar.general.v2'}]);
const bounded=fixture('bar');bounded.title='t'.repeat(180);for(const k of ['prototype','purpose','limits'])bounded[k]='p'.repeat(4000);bounded.source='s'.repeat(8000);
for(const [key,max] of [['title',180],['prototype',4000],['purpose',4000],['limits',4000]]){const bad=structuredClone(bounded);bad[key]='x'.repeat(max+1);await assert.rejects(submit('bounds',[bad],async()=>{throw Error('must reject before rendering');}),new RegExp(key+' requires nonempty text of at most '+max));}
assert.equal((await submit('bounds',[bounded],async r=>{await validateEnvelope(r);return {png:'outputs/bounds/bar.png'};})).status,'completed');

const form=kind=>JSON.stringify(JSON.parse(fs.readFileSync(path.join(abilityDir,'forms-v2',kind+'.general.v2.json'),'utf8')).dataContract);
for(const value of ['class','abstract','interface','enum','record']){assert(form('class').includes(value));const data=native('class');data.types[0].kind=value;validateSchema('class',data);}
for(const value of ['dependency','association','inheritance','realization','composition','aggregation']){assert(form('class').includes(value));const data=native('class');data.relationships[0].kind=value;validateSchema('class',data);}
for(const value of ['start','active','waiting','decision','success','failure','neutral','external']){assert(form('lifecycle').includes(value));const data=native('lifecycle');data.states[0].type=value;validateSchema('lifecycle',data);}
for(const value of ['observed','illustrative']){assert(form('timeline').includes(value));const data=native('timeline');data.meta.evidence=value;validateSchema('timeline',data);}
for(const value of ['default','change','alert','action','recovery']){assert(form('timeline').includes(value));const data=native('timeline');data.events[0].kind=value;validateSchema('timeline',data);}
for(const [kind,key,bad] of [['class','kind','implementation'],['lifecycle','type','end'],['timeline','evidence','planned']]){const data=native(kind);if(kind==='class')data.relationships[0][key]=bad;else if(kind==='lifecycle')data.states[0][key]=bad;else data.meta[key]=bad;assert.throws(()=>validateSchema(kind,data));}
await navigate('no_chart');assert.equal((await dispatch({action:'exit',session:'no_chart',reason:'Text is clearer.'})).stage,'exited');
process.stdout.write(JSON.stringify({ok:true,charts:14,dispatch:'no-browser',nativeSchema:'pinned enums'}));
"""
    environment = {**os.environ, "CHART_TOOLKIT_DATA_ROOT": str(tmp_path)}
    process = subprocess.run(
        [node, "--input-type=module", "-e", script, json.dumps([str(ABILITY), str(ASSETS), str(FIXTURES), str(tmp_path)])],
        cwd=ROOT, env=environment, capture_output=True, encoding="utf-8", errors="replace", timeout=30,
    )
    assert process.returncode == 0, process.stdout + "\n" + process.stderr
    assert json.loads(process.stdout)["ok"] is True
