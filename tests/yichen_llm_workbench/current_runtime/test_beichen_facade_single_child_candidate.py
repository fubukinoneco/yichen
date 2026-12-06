"""One isolated native-envelope candidate; no App, real provider or old Data."""
import time

from core.yichen_llm_workbench.v2.sidecar_runtime import SIDECAR_BEICHEN_TASK_PORT_REF
from .current_kernel_fixture import current_kernel_fixture
from .test_current_child_diagnostics import enable_children
from .test_current_task_flow import proposal_response,response,task_state
from ..v2.test_sidecar_runtime import _call


def test_beichen_facade_parent_child_parent_is_three_physical_calls_once(tmp_path,monkeypatch):
    phases=[]
    def respond(request):
        state=task_state(request)
        if state['goal']=='Return the isolated child result.':
            phases.append('child')
            return response('Isolated child completed.')
        if not state['history']:
            phases.append('parent_allocate')
            guidance=state['child_guidance']
            return proposal_response({'kind':'progress','proposal':{'summary':'Allocate exactly one isolated child.',
                'child_allocations':[{'candidate_ref':'isolated-one','objective':'Return the isolated child result.',
                    'completion_contract':{'summary':'One child result','criteria':['Return the isolated child result']},
                    'proposed_model_option_ref':guidance['model_options'][0],
                    'selection_reason':'One bounded candidate.','capability_subset':[]}]}})
        phases.append('parent_finalize')
        child,=[row for row in state['history'] if row['kind']=='child']
        assert child['candidate_ref']=='isolated-one' and child['terminal_state']=='completed'
        assert child['conclusion']=='Isolated child completed.'
        return response('Isolated parent completed.')

    started=time.perf_counter()
    with current_kernel_fixture(tmp_path,monkeypatch,respond,runtime_concurrency=1,sidecar_facade=True) as f:
        enable_children(f,1)
        calls=[];dispatch=type(f.host).dispatch_trusted_host_task
        def observed(host,**kwargs):
            if host is f.host:calls.append(kwargs['payload']['operation'])
            return dispatch(host,**kwargs)
        monkeypatch.setattr(type(f.host),'dispatch_trusted_host_task',observed)
        caller={'person_id':'8'*64,'workspace_id':'9'*32,'instance_id':'beichen-primary'}
        task={'schema_version':'2.0','operation':'llm.task.submit','caller_idempotency_key':'one-isolated-native-candidate',
            'task_port_ref':SIDECAR_BEICHEN_TASK_PORT_REF,'external_task_ref':'batk_isolated_candidate',
            'goal':'Return the isolated parent result.',
            'acceptance_contract':{'summary':'One parent conclusion','criteria':['Use exactly one child result']}}
        def call(operation,payload):
            result=_call(f.sidecar,'beichen.llm_workbench.task.'+operation,{'caller_scope':caller,'task':payload})
            assert result.failure is None,result.failure
            return result.completed
        accepted=call('submit',task)
        assert accepted['admitted']
        parent=next(row for row in f.kernel.coordinator.sessions() if row.spec.parent_execution_id is None)
        assert parent.done.wait(20),'Isolated fixed provider did not finish'
        parent.future.result()
        child,=[row for row in f.kernel.coordinator.sessions() if row is not parent]
        assert parent.terminal_disposition.value==child.terminal_disposition.value=='completed'
        assert child.parent_delivery_complete and child.spec.parent_execution_id==parent.execution_id
        assert child.spec.root_execution_id==parent.execution_id and child.candidate_ref=='isolated-one'
        assert not parent.errors and not child.errors
        assert phases==['parent_allocate','child','parent_finalize'] and len(f.calls)==3
        assert call('submit',task)['execution_ref']==accepted['execution_ref'] and len(f.calls)==3
        reports=call('terminal-report.pull',{'schema_version':'2.0','operation':'llm.task.terminal-report.pull','limit':10})['reports']
        report,=reports
        assert report['execution_ref']==accepted['execution_ref'] and report['external_task_ref']=='batk_isolated_candidate'
        acknowledged=call('terminal-report.ack',{'schema_version':'2.0','operation':'llm.task.terminal-report.ack',
            'caller_idempotency_key':'ack-one-isolated-candidate','report_ref':report['report_ref'],'disposition':'accepted'})
        assert acknowledged['acknowledged']
        assert call('terminal-report.pull',{'schema_version':'2.0','operation':'llm.task.terminal-report.pull','limit':10})['reports']==[]
        assert calls==['llm.task.submit','llm.task.submit','llm.task.terminal-report.pull','llm.task.terminal-report.ack','llm.task.terminal-report.pull']
        assert len(f.calls)==3
        print({'parent_execution_id':parent.execution_id,'child_execution_id':child.execution_id,
            'candidate_ref':child.candidate_ref,'native_envelope_task_calls':len(calls),'physical_calls':3,
            'provider_retries':0,'terminal_reports':1,'elapsed_seconds':round(time.perf_counter()-started,4)})
