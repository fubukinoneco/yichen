from pathlib import Path
import subprocess

import pytest


UI = Path(__file__).resolve().parents[2] / "core/beichen_hub/native_ui"


@pytest.mark.parametrize("page", ["formal-tables", "formal-memory"])
@pytest.mark.parametrize("older_failure", [True, False])
def test_only_current_list_request_may_publish_a_result(page: str, older_failure: bool) -> None:
    source = (UI / f"{page}.js").read_text(encoding="utf-8")
    if page == "formal-tables":
        source = source.split("async function loadXingshiData()", 1)[1]
        read = source.split("  const read = async", 1)[1].split("  const selectionState", 1)[0]
    else:
        read = source.split("  const read = async", 1)[1].split("  const reportRead", 1)[0]
    script = """
const assert=require('node:assert/strict');
let generation=0,current=null,detail=null,view='dialogue',notice='',pageNotice='',loading=false;
let scope='current-owner',renders=0,stateWrites=0;
const page={page:1,pageSize:10},pages={dialogue:page},DEFAULT_PAGE_SIZE=10;
const FORMAL_MEMORY_PAGE_SIZES=[1,5,10,20,50],FORMAL_MEMORY_VIEWS={dialogue:{dataset:'formal_memory_dialogue'}};
const dataset='cognition',query='',selected=new Map(),definition={};
const xingshiTableScopeKey=()=>scope,xingshiAssertTableScope=value=>assert.equal(value,scope);
const render=()=>{renders++},showState=()=>{stateWrites++};
const pending=[];
const queryXingshiPageAdaptive=()=>new Promise((resolve,reject)=>pending.push({resolve,reject}));
const read=async """ + read + """
(async()=>{
 const old=read(),fresh=read();
 pending[1].resolve({result:{records:[],marker:'fresh'},adjustmentNotice:''});
 await fresh;
""" + ("pending[0].reject(new Error('obsolete failure'));" if older_failure else
           "pending[0].resolve({result:{records:[],marker:'obsolete'},adjustmentNotice:''});") + """
 await old;
 assert.equal(current.marker,'fresh');assert.equal(renders,1);assert.equal(stateWrites,0);
 const wrongOwner=read();scope='new-owner';
 pending[2].reject(new Error('old owner'));await wrongOwner;
 assert.equal(stateWrites,0);
})().catch(error=>{console.error(error);process.exitCode=1});
"""
    result = subprocess.run(["node", "-"], input=script, encoding="utf-8", capture_output=True, timeout=20)
    assert result.returncode == 0, result.stderr
