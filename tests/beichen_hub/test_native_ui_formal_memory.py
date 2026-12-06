from pathlib import Path
import subprocess

from core.beichen_hub import native_frontend


def test_formal_memory_paging_and_editable_zone_contract(tmp_path: Path) -> None:
    root = Path(native_frontend.__file__).with_name("native_ui")
    source = "\n".join(
        (root / name).read_text(encoding="utf-8")
        for name in ("pagination.js", "table-fields.js", "formal-memory.js")
    )
    harness = source + r"""
const assert=require('node:assert/strict');
assert.deepEqual(FORMAL_MEMORY_PAGE_SIZES,[1,5,10,20,50]);
assert.deepEqual(PAGE_SIZE_OPTIONS,[1,5,10,20,50,100]);
assert.equal(FORMAL_MEMORY_VIEWS.dialogue.dataset,'formal_memory_dialogue');
assert.equal(FORMAL_MEMORY_VIEWS.all.dataset,'formal_memory');
assert.equal(normalizePageState({page:1,pageSize:100},200).pageSize,100);
assert.equal(normalizePageState({page:1,pageSize:100},200,FORMAL_MEMORY_PAGE_SIZES).pageSize,20);
const input=(value,key)=>({value,dataset:{xMemoryPath:key},attributes:{},focused:false,
  removeAttribute(name){delete this.attributes[name]},setAttribute(name,value){this.attributes[name]=value},focus(){this.focused=true}});
const type=input('human_message.text');
const paths=[input('qq','ingress_domain'),input('account','stable_endpoint'),input('group','activity_scope')];
const scope={querySelector:()=>type,querySelectorAll:()=>paths};
const original={canonical_memory_id:'memory-1',zone_schema_version:1,path:{},memory_type:'old.type',
  source_identity:{actor:{name:'frozen'}},body_parts:[{text:'preserve body'}],relations:[{kind:'preserve relation'}],memory_status:{state:'complete'}};
const draft=validateFormalMemoryDraft(scope,original);
assert.equal(draft.body_parts,original.body_parts);
assert.equal(draft.source_identity,original.source_identity);
assert.equal(draft.relations,original.relations);
assert.equal(draft.memory_status,original.memory_status);
assert.equal(draft.memory_type,'human_message.text');
assert.deepEqual(draft.path,{ingress_domain:'qq',stable_endpoint:'account',activity_scope:'group'});
type.value='bad';assert.throws(()=>validateFormalMemoryDraft(scope,original),/两个非空部分/);
assert.equal(type.focused,true);assert.equal(type.attributes['aria-invalid'],'true');
type.value='human_message.text';paths[2].value='';
assert.throws(()=>validateFormalMemoryDraft(scope,original),/活动范围不能为空/);
assert.equal(paths[2].focused,true);
paths[2].value='字'.repeat(342);
assert.throws(()=>validateFormalMemoryDraft(scope,original),/1024 字节/);
assert.match(formalMemoryFailure(new Error('xingshi.formal_memory_maintenance_conflict'),'提交'),/本次修改未保存.*草稿仍保留/);
const reauthFailure=formalMemoryFailure(new Error('xingshi.formal_memory_maintenance_reauth_failed'),'提交');
assert.match(reauthFailure,/治理授权.*身份复验.*保存校验.*草稿仍保留/);
assert.doesNotMatch(reauthFailure,/核对.*人物 ID|密码错误/);
"""
    script = tmp_path / "formal_memory_contract.cjs"
    script.write_text(harness, encoding="utf-8")
    completed = subprocess.run(["node", str(script)], capture_output=True, text=True)
    assert completed.returncode == 0, completed.stderr
