use super::*;
use std::sync::{Arc,atomic::{AtomicBool,AtomicUsize,Ordering}};
use yichen_postgres_runtime::{BootstrapCredential,DatabaseTarget,PostgresClusterInitializer,
    PostgresProcessManager,WorkspaceDatabaseKey};
use yichen_contracts::{IdempotencyContext,ServerConversationGuestAiRegisterRequest,ServerConversationGuestAiPullRequest,
    ServerConversationGuestAiAckRequest,ServerConversationGuestAiPublishRequest,ServerConversationMessageSendRequest,
    ServerConversationMessageTarget,ServerConversationSessionRequest,PdiIssuedEventSourceV3,PdiRelayAiPublishV3,
    PdiRelayPullV3,PdiRelayAckV3,WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION};

#[path = "conversation_session_tests.rs"]
mod managed_sessions;

struct PollReader(Option<std::thread::JoinHandle<Result<yichen_contracts::ConversationLivePollResult,ServerConversationError>>>);
impl PollReader {
    fn join(mut self)->std::thread::Result<Result<yichen_contracts::ConversationLivePollResult,ServerConversationError>> {
        self.0.take().unwrap().join()
    }
}
impl Drop for PollReader {
    fn drop(&mut self) {if let Some(thread)=self.0.take() {let _=thread.join();}}
}

struct NativeFixture;
impl PersonalConversationAdmission for NativeFixture {
    type Guard<'a> = ();
    fn enter<'a>(&'a self,_:&PersonalConversationPrincipal)->Result<(),ServerConversationError> {Ok(())}
}
#[derive(Default)]
struct ReaderFence { revoked:AtomicBool, enters:AtomicUsize }
impl PersonalConversationAdmission for ReaderFence {
    type Guard<'a> = ();
    fn enter<'a>(&'a self,_:&PersonalConversationPrincipal)->Result<(),ServerConversationError> {
        self.enters.fetch_add(1,Ordering::SeqCst);
        if self.revoked.load(Ordering::SeqCst) {Err(ServerConversationError::native_admission_rejected())} else {Ok(())}
    }
}
fn principal(device:char,source:&str)->PersonalConversationPrincipal {
    let person="a".repeat(64);let device=device.to_string().repeat(32);
    let mut account=Sha256::new();account.update(b"yichen.native-device-principal.v1\0");
    account.update(person.as_bytes());account.update(b"\0");account.update(device.as_bytes());
    PersonalConversationPrincipal::from_native_authority(
        PersonalConversationHostBinding::from_native_profile("a".repeat(64),"b".repeat(32),"local".into(),"synthetic_database".into()).unwrap(),
        person,device,source.into(),format!("{:x}",account.finalize()),"f".repeat(32),1).unwrap()
}
fn publish(principal:&PersonalConversationPrincipal,thread:&str,id:&str,text:&str)->PersonalConversationPublish {
    PersonalConversationPublish {conversation_id:thread.into(),mutation_id:id.into(),body:text.into(),reply_to_message_id:None,
        author:PersonalConversationAuthor {actor_id:principal.native_principal_id().into(),actor_kind:PersonalConversationActorKind::Human,
            display_name:"Synthetic Human".into(),source_device_id:principal.device_id().into(),
            source_workspace_id:principal.source_workspace_id().into(),avatar_data_url:None}}
}
fn reader(store:&Arc<PostgresConversationStore>,principal:&PersonalConversationPrincipal,thread:&str,scope_key:&str,
    fence:Arc<ReaderFence>)->PollReader {
    let store=store.clone();let principal=principal.clone();let conversation=thread.to_owned();
    let handle=PollReader(Some(std::thread::spawn(move||store.personal_live_poll(&principal,fence.as_ref(),&conversation,"fresh-view",10))));
    crate::live_conversation::wait_for_test_reader(scope_key,thread);
    handle
}

fn server_reader(store:&Arc<PostgresConversationStore>,session:&ServerConversationSessionRequest,thread:&str)->PollReader {
    let store=store.clone();let session=session.clone();let conversation=thread.to_owned();let workspace=session.workspace_id.clone();
    let handle=PollReader(Some(std::thread::spawn(move||store.live_poll(&session,&conversation,"server-fresh-view",100))));
    crate::live_conversation::wait_for_test_reader(&workspace,thread);
    handle
}
fn id(value:u64)->String {format!("{value:032x}")}
fn grant<T:serde::Serialize>(action:&str,mutation:&str,request:&T)->IdempotencyContext {
    IdempotencyContext::new(mutation,format!("{:x}",Sha256::digest(serde_json::to_vec(&json!({"action":action,"arguments":request})).unwrap())),
        WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION).unwrap()
}
fn assert_server_row(client:&mut postgres::Client,body:&yichen_contracts::ConversationLiveBody,workspace:&str,thread:&str,actor:&str) {
    let row=client.query_one("SELECT message_id,workspace_event_sequence,author_member_id,body_text FROM yichen_server.conversation_messages
        WHERE workspace_id=$1 AND thread_id=$2 AND message_id=$3",&[&workspace,&thread,&body.message_id]).unwrap();
    assert_eq!(body.workspace_id,workspace);assert_eq!(body.conversation_id,thread);assert_eq!(body.role,"assistant");
    assert_eq!(body.channel,yichen_contracts::BeichenActivityChannel::ServerFramework);
    assert_eq!(body.message_id,row.get::<_,String>(0));assert_eq!(body.sequence,row.get::<_,i64>(1) as u64);
    assert_eq!(body.author_id,actor);assert_eq!(body.author_id,row.get::<_,String>(2));assert_eq!(body.text,row.get::<_,String>(3));
}

fn ai_publication(id:&str,event:&PersonalConversationEvent)->PersonalConversationAiPublish {
    let fixture:Value=serde_json::from_str(include_str!("../tests/fixtures/pdi_python_public_output_v1.json")).unwrap();
    let mut output=fixture["publication"]["output"].clone();
    output["action_id"]=json!(format!("sout_{}",&canonical_fingerprint(&json!(["pdi.external.action.v1",id])).unwrap()[..32]));
    output["case_id"]=json!(format!("run_{}",&canonical_fingerprint(&json!(["pdi.external.case.v1",id])).unwrap()[..32]));
    output["payload_parts"][0]["part_id"]=json!(format!("part_{}",&canonical_fingerprint(&json!(["pdi.external.part.v1",id,0])).unwrap()[..32]));
    let session=format!("framework:local:{}:{}",event.conversation.kind,event.conversation.id);
    output["target"]["target_id"]=json!(session);
    output["target"]["kind"]=json!(if event.conversation.kind=="direct" {"direct_session"} else {"group_session"});
    output["target"]["address"]=json!({"workspace_id":"local","transport":"personal","conversation_id":event.conversation.id,
        "account_id":event.actor.account_id,"session_id":session,"scope":event.conversation.kind});
    output["payload_parts"][0]["content"]=json!("actual committed AI body");
    PersonalConversationAiPublish {publication_id:id.into(),event_id:event.event_id.clone(),conversation_id:event.conversation.id.clone(),
        output_sha256:canonical_fingerprint(&output).unwrap(),output}
}

fn relay_publication(id:&str,issued:&PdiIssuedEventSourceV3)->PdiRelayAiPublishV3 {
    let event=PersonalConversationEvent {event_id:issued.event.event_id.clone(),actor:PersonalConversationEventActor {
        kind:"user".into(),account_id:issued.event.actor.account_id.clone(),display_name:issued.event.actor.display_name.clone()},
        conversation:PersonalConversationEventThread {id:issued.event.conversation.id.clone(),kind:issued.event.conversation.kind.clone()},
        text:issued.event.text.clone(),timestamp_ms:issued.event.timestamp_ms};
    let mut prepared=ai_publication(id,&event);
    let (workspace,transport)=match &issued.delivery.scope {
        yichen_contracts::PdiRelayScopeV1::Personal {workspace_id}=>(workspace_id,"personal"),
        yichen_contracts::PdiRelayScopeV1::Server {workspace_id,..}=>(workspace_id,"server"),
    };
    let session=format!("framework:{workspace}:{}:{}",event.conversation.kind,event.conversation.id);
    prepared.output["target"]["target_id"]=json!(session);
    prepared.output["target"]["address"]["session_id"]=json!(session);
    prepared.output["target"]["address"]["workspace_id"]=json!(workspace);
    prepared.output["target"]["address"]["transport"]=json!(transport);
    PdiRelayAiPublishV3 {publication_id:prepared.publication_id,event_id:prepared.event_id,conversation_id:prepared.conversation_id,
        output_sha256:canonical_fingerprint(&prepared.output).unwrap(),output:prepared.output,delivery:issued.delivery.clone()}
}

#[test]
fn personal_live_scope_key_binds_complete_host_data_not_a_wire_selected_scope() {
    let original=principal('c',"viewer");
    let key=personal_live_scope_key(original.host(),"internal-scope").unwrap();
    for field in 0..5 {
        let mut host=original.host().clone();let mut scope="internal-scope";
        match field {0=>host.person_id="d".repeat(64),1=>host.device_id="e".repeat(32),
            2=>host.source_workspace_id="another-host".into(),3=>host.database_binding="another-data".into(),_=>scope="another-scope"}
        assert_ne!(key,personal_live_scope_key(&host,scope).unwrap());
    }
}

#[test]
#[ignore = "requires a separately approved fresh owned PostgreSQL 17 fixture; never existing Data"]
fn personal_committed_live_owner_is_fresh_atomic_exact_and_revalidates_after_wait() {
    let runtime=std::path::PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime"));
    let root=std::path::PathBuf::from(std::env::var_os("YICHEN_PDI_LIVE_PG_ROOT").expect("fresh owned root"));
    assert!(!root.exists(),"only a new synthetic root is permitted");
    std::fs::create_dir_all(&root).unwrap();
    let credential=BootstrapCredential::from_secret("c".repeat(64)).unwrap();let cluster=root.join("Data");
    PostgresClusterInitializer::new(&runtime,&cluster).unwrap().initialize(&credential).unwrap();
    let mut manager=PostgresProcessManager::new(&runtime,&cluster,credential).unwrap();manager.start().unwrap();
    let outcome=std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let catalog=manager.database_catalog().unwrap();let key=WorkspaceDatabaseKey::new("a".repeat(32)).unwrap();
        catalog.ensure_workspace_database(&key).unwrap();let target=DatabaseTarget::workspace(&key);
        catalog.apply_migrations(&target,&crate::server_migration_set().unwrap()).unwrap();
        let store=Arc::new(PostgresConversationStore::new(catalog.connect(&target).unwrap()));
        let mut observer=catalog.connect(&target).unwrap();let human=principal('c',"viewer");
        assert!(store.personal_live_poll(&human,&NativeFixture,&"1".repeat(32),"missing",1).is_err());
        assert_eq!(observer.query_one("SELECT (SELECT count(*) FROM yichen_server.conversation_scopes)
            +(SELECT count(*) FROM yichen_server.conversation_actors)+(SELECT count(*) FROM yichen_server.conversation_threads)",&[]).unwrap().get::<_,i64>(0),0);
        let scope=store.personal_initialize(&human,&NativeFixture,2).unwrap();
        let route=personal_live_scope_key(human.host(),&scope.scope_id).unwrap();
        let fence=Arc::new(ReaderFence::default());let pending=reader(&store,&human,&scope.public_conversation_id,&route,fence.clone());
        let original=publish(&human,&scope.public_conversation_id,"first","first fresh");
        let receipt=store.personal_publish(&human,&NativeFixture,&original,3).unwrap();
        let body=pending.join().unwrap().unwrap().event.unwrap();
        assert_eq!(body.author_id,human.native_principal_id());assert_eq!(body.workspace_id,"local");
        let PersonalConversationReceipt::Published {message,..}=receipt else {panic!("published")};
        assert_eq!(body.message_id,message.message_id);assert_eq!(body.text,message.body);
        assert_eq!(fence.enters.load(Ordering::SeqCst),2,"one pre-wait and one return fence");

        observer.batch_execute("CREATE FUNCTION yichen_server.live_test_reject_commit() RETURNS trigger LANGUAGE plpgsql AS $$
            BEGIN IF NEW.body_text='commit_fail' THEN RAISE EXCEPTION 'synthetic commit failure'; END IF; RETURN NEW; END $$;
            CREATE CONSTRAINT TRIGGER live_test_reject_commit AFTER INSERT ON yichen_server.conversation_messages
            DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION yichen_server.live_test_reject_commit();").unwrap();
        let pending=reader(&store,&human,&scope.public_conversation_id,&route,Arc::new(ReaderFence::default()));
        store.personal_publish(&human,&NativeFixture,&original,4).unwrap();
        crate::live_conversation::assert_test_reader_has_no_event(&route,&scope.public_conversation_id);
        store.personal_receipt(&human,&NativeFixture,"first",4).unwrap();
        crate::live_conversation::assert_test_reader_has_no_event(&route,&scope.public_conversation_id);
        let rejected=ReaderFence::default();rejected.revoked.store(true,Ordering::SeqCst);
        assert!(store.personal_publish(&human,&rejected,&publish(&human,&scope.public_conversation_id,"rejected","not committed"),5).is_err());
        crate::live_conversation::assert_test_reader_has_no_event(&route,&scope.public_conversation_id);
        assert_eq!(store.personal_publish(&human,&NativeFixture,&publish(&human,&scope.public_conversation_id,"commit-fail","commit_fail"),5)
            .unwrap_err().kind(),ServerConversationErrorKind::OutcomeUnknown);
        crate::live_conversation::assert_test_reader_has_no_event(&route,&scope.public_conversation_id);
        store.personal_publish(&human,&NativeFixture,&publish(&human,&scope.public_conversation_id,"second","only next fresh"),6).unwrap();
        assert_eq!(pending.join().unwrap().unwrap().event.unwrap().text,"only next fresh");
        assert_eq!(observer.query_one("SELECT count(*) FROM yichen_server.conversation_messages WHERE body_text IN ('not committed','commit_fail')",&[]).unwrap().get::<_,i64>(0),0);

        let fence=Arc::new(ReaderFence::default());let pending=reader(&store,&human,&scope.public_conversation_id,&route,fence.clone());
        fence.revoked.store(true,Ordering::SeqCst);
        store.personal_publish(&human,&NativeFixture,&publish(&human,&scope.public_conversation_id,"revoked-reader","must not return"),7).unwrap();
        assert!(pending.join().unwrap().is_err());
        assert_eq!(fence.enters.load(Ordering::SeqCst),2);
        let other=principal('d',"other-source");
        assert!(store.personal_live_poll(&other,&NativeFixture,&scope.public_conversation_id,"not-registered",8).is_err());
        let mut other_data=human.clone();other_data.host.database_binding="other data".into();
        assert!(store.personal_live_poll(&other_data,&NativeFixture,&scope.public_conversation_id,"wrong-data",8).is_err());

        let receiver=principal('d',"ai-source");
        store.personal_profile_publish(&receiver,&NativeFixture,&PersonalConversationProfilePublish {
            revision:"live-1".into(),display_name:"Actual AI".into(),avatar_data_url:None},9).unwrap();
        store.personal_set_accepting(&receiver,&NativeFixture,true,10).unwrap();
        let contact=store.personal_directory(&human,&NativeFixture,None,40,11).unwrap().contacts.into_iter()
            .find(|entry|entry.source_workspace_id=="ai-source").unwrap();
        store.personal_publish(&human,&NativeFixture,&publish(&human,&contact.conversation_id,"ai-input","AI input"),12).unwrap();
        let page=store.personal_pull(&receiver,&NativeFixture,None,40,13).unwrap();
        let event=page.events.iter().find(|event|event.text=="AI input").unwrap();
        store.personal_ack(&receiver,&NativeFixture,&page.events.iter().map(|event|event.event_id.clone()).collect::<Vec<_>>(),14).unwrap();
        let pending=reader(&store,&human,&contact.conversation_id,&route,Arc::new(ReaderFence::default()));
        let mut hint=ai_publication("legacy-hint",event);hint.output["payload_parts"][0]["part_type"]=json!("system_hint");
        hint.output_sha256=canonical_fingerprint(&hint.output).unwrap();
        store.personal_ai_publish(&receiver,&NativeFixture,&hint,15).unwrap();
        crate::live_conversation::assert_test_reader_has_no_event(&route,&contact.conversation_id);
        store.personal_ai_publish(&receiver,&NativeFixture,&ai_publication("legacy-body",event),16).unwrap();
        let body=pending.join().unwrap().unwrap().event.unwrap();
        assert_eq!(body.author_id,contact.actor_id);assert_eq!(body.role,"assistant");assert_eq!(body.text,"actual committed AI body");

        store.personal_publish(&human,&NativeFixture,&publish(&human,&contact.conversation_id,"v3-input","v3 AI input"),17).unwrap();
        let selector=yichen_contracts::PdiRelayScopeV1::Personal {workspace_id:"local".into()};
        let page=store.pdi_v3_pull(&receiver,&NativeFixture,&yichen_contracts::PdiRelayPullV3 {scope:selector,cursor:None,limit:40},None,18).unwrap();
        let issued=page.events.iter().find(|issued|issued.event.text=="v3 AI input").unwrap();
        store.pdi_v3_ack(&receiver,&NativeFixture,&yichen_contracts::PdiRelayAckV3 {deliveries:vec![issued.delivery.clone()]},None,19).unwrap();
        let event=PersonalConversationEvent {event_id:issued.event.event_id.clone(),actor:PersonalConversationEventActor {
            kind:"user".into(),account_id:issued.event.actor.account_id.clone(),display_name:issued.event.actor.display_name.clone()},
            conversation:PersonalConversationEventThread {id:issued.event.conversation.id.clone(),kind:issued.event.conversation.kind.clone()},
            text:issued.event.text.clone(),timestamp_ms:issued.event.timestamp_ms};
        let legacy=ai_publication("v3-body",&event);
        let publication=yichen_contracts::PdiRelayAiPublishV3 {publication_id:legacy.publication_id,event_id:legacy.event_id,
            conversation_id:legacy.conversation_id,output:legacy.output,output_sha256:legacy.output_sha256,delivery:issued.delivery.clone()};
        let pending=reader(&store,&human,&contact.conversation_id,&route,Arc::new(ReaderFence::default()));
        store.pdi_v3_ai_publish(&receiver,&NativeFixture,&publication,None,20).unwrap();
        assert_eq!(pending.join().unwrap().unwrap().event.unwrap().author_id,contact.actor_id);
        let pending=reader(&store,&human,&contact.conversation_id,&route,Arc::new(ReaderFence::default()));
        store.pdi_v3_ai_publish(&receiver,&NativeFixture,&publication,None,21).unwrap();
        crate::live_conversation::assert_test_reader_has_no_event(&route,&contact.conversation_id);
        store.pdi_v3_ai_receipt(&receiver,&NativeFixture,&publication.publication_id,&publication.delivery,None,21).unwrap();
        crate::live_conversation::assert_test_reader_has_no_event(&route,&contact.conversation_id);
        store.personal_publish(&human,&NativeFixture,&publish(&human,&contact.conversation_id,"after-receipt","only later fresh"),22).unwrap();
        assert_eq!(pending.join().unwrap().unwrap().event.unwrap().text,"only later fresh");

        // One original Server owner in the same migrated database covers all three producers.
        let local=principal('b',"local");let workspace="7".repeat(32);let server_id="8".repeat(32);
        let server=crate::PostgresServerStore::new(catalog.connect(&target).unwrap());
        server.prepare(&crate::ServerWorkspaceRecord {workspace_id:workspace.clone(),server_id:server_id.clone(),
            display_name:"Committed live fixture".into(),server_public_key:"3".repeat(64),tls_certificate_sha256:"4".repeat(64),
            license_expires_at_unix_ms:None,state:crate::ServerWorkspaceState::Provisioning,created_at_unix_ms:30,activated_at_unix_ms:None},
            &crate::ServerOwnerRecord {workspace_id:workspace.clone(),person_id:local.person_id().into(),identity_public_key:"6".repeat(64),
                device_id:local.device_id().into(),device_public_key:"8".repeat(64),bound_at_unix_ms:30}).unwrap();
        server.activate(&workspace,31).unwrap();
        let verified=crate::VerifiedServerRuntimeBinding {workspace:server.workspace(&workspace).unwrap(),owner:server.owner(&workspace).unwrap()};
        let membership=crate::PostgresMembershipStore::new(catalog.connect(&target).unwrap());
        let member=membership.read_owner_principal(&verified.owner).unwrap().unwrap();
        let binding=PdiConversationServerBinding::from_verified_runtime(&verified,&member,local.host().clone()).unwrap();
        let native_author=PdiConversationNativeAuthor::from_native_authority(binding.clone(),&local).unwrap();
        let sessions=crate::PostgresSessionStore::new(catalog.connect(&target).unwrap());
        let authenticated=sessions.establish_owner_local(&workspace,local.person_id(),local.device_id(),32).unwrap();
        let owner_session=ServerConversationSessionRequest {workspace_id:workspace.clone(),session_id:authenticated.session_id.clone(),
            member_id:authenticated.member_id.clone(),session_policy_generation:authenticated.policy_generation};
        let guest_session=ServerConversationSessionRequest {workspace_id:workspace.clone(),session_id:"4".repeat(32),
            member_id:"3".repeat(32),session_policy_generation:authenticated.policy_generation};
        let generation=authenticated.policy_generation as i64;
        observer.execute("INSERT INTO yichen_server.members(member_id,workspace_id,server_id,person_id,display_name,role,status,
            group_ids_json,policy_generation,created_at_unix_ms,updated_at_unix_ms,primary_role_id)
            VALUES($1,$2,$3,$4,'Legacy guest','member','active','[]',$5,32,32,'member')",
            &[&guest_session.member_id,&workspace,&server_id,&"5".repeat(64),&generation]).unwrap();
        observer.execute("INSERT INTO yichen_server.member_devices(workspace_id,member_id,device_id,device_public_key,device_name,
            device_type,status,added_at_unix_ms) VALUES($1,$2,$3,$4,'Fixture device','desktop','allowed',32)",
            &[&workspace,&guest_session.member_id,&"6".repeat(32),&"e".repeat(64)]).unwrap();
        observer.execute("INSERT INTO yichen_server.short_sessions(session_id,workspace_id,server_id,member_id,person_id,device_id,
            policy_generation,state,created_at_unix_ms,last_seen_at_unix_ms,idle_expires_at_unix_ms,expires_at_unix_ms)
            VALUES($1,$2,$3,$4,$5,$6,$7,'active',32,32,100000,100000)",
            &[&guest_session.session_id,&workspace,&server_id,&guest_session.member_id,&"5".repeat(64),&"6".repeat(32),&generation]).unwrap();
        for session in [&owner_session,&guest_session] {
            sessions.install_session_capabilities(&session.session_id,&["conversation.read".into(),"conversation.write".into()],32).unwrap();
        }
        let legacy_source="9".repeat(32);
        let registration=ServerConversationGuestAiRegisterRequest {mutation_id:id(100),source_workspace_id:legacy_source.clone(),
            display_name:"Legacy guest AI".into(),avatar_data_url:None,enabled:true};
        let legacy_actor=store.register_guest_ai_idempotent(&guest_session,&registration,33,
            &grant("register",&registration.mutation_id,&registration),10000).unwrap().0.actor.actor_id;
        observer.execute("UPDATE yichen_server.workspace_content_exports SET enabled=true WHERE workspace_id=$1 AND content_id='server.beichen_chat'",&[&workspace]).unwrap();
        let framework_actor=store.synchronize_framework_actor(&workspace,"Host AI",None,34).unwrap().actor_id;
        store.pdi_v3_set_server_exposure(&local,&NativeFixture,&binding,true,35).unwrap();
        let source_profile=store.pdi_v3_source_profile(&receiver,&NativeFixture,35).unwrap();
        store.pdi_v3_set_accepting(&receiver,&NativeFixture,&binding.scope(),Some(&binding),Some(&source_profile),true,36).unwrap();
        let input=ServerConversationMessageSendRequest {session:owner_session.clone(),mutation_id:id(101),target:ServerConversationMessageTarget::PublicRoom,
            reply_to_message_id:None,body_text:"Server input".into(),created_at_unix_ms:40};
        let public=store.send_idempotent_native(&input,&grant("send",&input.mutation_id,&input),10000,&native_author,&NativeFixture).unwrap().0.thread.thread_id;
        let batch=store.guest_ai_pull(&guest_session,&ServerConversationGuestAiPullRequest {source_workspace_id:legacy_source.clone()},41).unwrap();
        let sequence=batch.deliveries.iter().map(|delivery|delivery.message.workspace_event_sequence).max().unwrap();
        let ack=ServerConversationGuestAiAckRequest {mutation_id:id(102),source_workspace_id:legacy_source.clone(),actor_id:legacy_actor.clone(),sequence};
        store.acknowledge_guest_ai_idempotent(&guest_session,&ack,42,&grant("ack",&ack.mutation_id,&ack),10000).unwrap();
        let relay=store.pdi_v3_pull(&receiver,&NativeFixture,&PdiRelayPullV3 {scope:binding.scope(),cursor:None,limit:40},Some(&binding),43).unwrap();
        let issued=relay.events.iter().find(|issued|issued.event.text=="Server input").unwrap();
        store.pdi_v3_ack(&receiver,&NativeFixture,&PdiRelayAckV3 {deliveries:vec![issued.delivery.clone()]},Some(&binding),44).unwrap();
        let relay_actor=issued.delivery.recipient_actor_ref.clone();

        let request=relay_publication("server-live-v3",issued);
        let pending=server_reader(&store,&owner_session,&public);
        store.pdi_v3_ai_publish(&receiver,&NativeFixture,&request,Some(&binding),51).unwrap();
        let body=pending.join().unwrap().unwrap().event.unwrap();assert_server_row(&mut observer,&body,&workspace,&public,&relay_actor);
        let pending=server_reader(&store,&owner_session,&public);
        store.pdi_v3_ai_publish(&receiver,&NativeFixture,&request,Some(&binding),52).unwrap();
        crate::live_conversation::assert_test_reader_has_no_event(&workspace,&public);
        store.pdi_v3_ai_receipt(&receiver,&NativeFixture,&request.publication_id,&request.delivery,Some(&binding),52).unwrap();
        crate::live_conversation::assert_test_reader_has_no_event(&workspace,&public);
        let mut failure=relay_publication("server-live-v3-failure",issued);failure.output["payload_parts"][0]["content"]=json!("commit_fail");
        failure.output_sha256=canonical_fingerprint(&failure.output).unwrap();
        assert_eq!(store.pdi_v3_ai_publish(&receiver,&NativeFixture,&failure,Some(&binding),53).unwrap_err().kind(),ServerConversationErrorKind::OutcomeUnknown);
        crate::live_conversation::assert_test_reader_has_no_event(&workspace,&public);
        store.pdi_v3_ai_publish(&receiver,&NativeFixture,&relay_publication("server-live-v3-next",issued),Some(&binding),54).unwrap();
        assert_server_row(&mut observer,&pending.join().unwrap().unwrap().event.unwrap(),&workspace,&public,&relay_actor);

        let legacy=ServerConversationGuestAiPublishRequest {mutation_id:id(103),source_workspace_id:legacy_source.clone(),actor_id:legacy_actor.clone(),
            conversation_id:public.clone(),publication_id:"server-legacy-live".into(),text:"Actual legacy committed body".into()};
        let pending=server_reader(&store,&owner_session,&public);
        let result=store.publish_guest_ai_idempotent(&guest_session,&legacy,55,&grant("publish",&legacy.mutation_id,&legacy),10000).unwrap().0;
        let body=pending.join().unwrap().unwrap().event.unwrap();assert_eq!(body.message_id,result.message_id);
        assert_server_row(&mut observer,&body,&workspace,&public,&legacy_actor);
        let pending=server_reader(&store,&owner_session,&public);
        assert_eq!(store.publish_guest_ai_idempotent(&guest_session,&legacy,56,&grant("publish",&legacy.mutation_id,&legacy),10000).unwrap().1,
            yichen_contracts::IdempotencyResultOrigin::Reused);
        crate::live_conversation::assert_test_reader_has_no_event(&workspace,&public);
        let mut duplicate=legacy.clone();duplicate.mutation_id=id(104);
        store.publish_guest_ai_idempotent(&guest_session,&duplicate,56,&grant("publish",&duplicate.mutation_id,&duplicate),10000).unwrap();
        crate::live_conversation::assert_test_reader_has_no_event(&workspace,&public);
        let mut failure=legacy.clone();failure.mutation_id=id(105);failure.publication_id="legacy-commit-fail".into();failure.text="commit_fail".into();
        assert!(store.publish_guest_ai_idempotent(&guest_session,&failure,57,&grant("publish",&failure.mutation_id,&failure),10000).is_err());
        crate::live_conversation::assert_test_reader_has_no_event(&workspace,&public);
        let mut next=legacy.clone();next.mutation_id=id(106);next.publication_id="legacy-next-fresh".into();
        store.publish_guest_ai_idempotent(&guest_session,&next,58,&grant("publish",&next.mutation_id,&next),10000).unwrap();
        assert_server_row(&mut observer,&pending.join().unwrap().unwrap().event.unwrap(),&workspace,&public,&legacy_actor);

        let pending=server_reader(&store,&owner_session,&public);
        let result=store.publish_framework_reply_with_live_body(&workspace,&public,"framework-fresh","Actual framework body",59,true).unwrap();
        let body=pending.join().unwrap().unwrap().event.unwrap();assert_eq!(body.message_id,result);
        assert_server_row(&mut observer,&body,&workspace,&public,&framework_actor);
        let pending=server_reader(&store,&owner_session,&public);
        store.publish_framework_reply_with_live_body(&workspace,&public,"framework-fresh","Actual framework body",60,true).unwrap();
        crate::live_conversation::assert_test_reader_has_no_event(&workspace,&public);
        store.publish_framework_reply(&workspace,&public,"framework-compat","Compat history, no display proof",60).unwrap();
        crate::live_conversation::assert_test_reader_has_no_event(&workspace,&public);
        store.publish_framework_reply_with_live_body(&workspace,&public,"framework-error","Safe error/status history",60,false).unwrap();
        crate::live_conversation::assert_test_reader_has_no_event(&workspace,&public);
        assert!(store.publish_framework_reply_with_live_body(&workspace,&public,"framework-empty","",60,true).is_err());
        crate::live_conversation::assert_test_reader_has_no_event(&workspace,&public);
        assert!(store.publish_framework_reply_with_live_body(&workspace,&public,"framework-failure","commit_fail",60,true).is_err());
        crate::live_conversation::assert_test_reader_has_no_event(&workspace,&public);
        store.publish_framework_reply_with_live_body(&workspace,&public,"framework-next","Only next committed framework body",61,true).unwrap();
        assert_server_row(&mut observer,&pending.join().unwrap().unwrap().event.unwrap(),&workspace,&public,&framework_actor);

        let private_input=ServerConversationMessageSendRequest {session:owner_session.clone(),mutation_id:id(107),
            target:ServerConversationMessageTarget::DirectMember {member_id:relay_actor.clone()},reply_to_message_id:None,
            body_text:"Server private input".into(),created_at_unix_ms:62};
        let private=store.send_idempotent_native(&private_input,&grant("send",&private_input.mutation_id,&private_input),10000,&native_author,&NativeFixture).unwrap().0.thread.thread_id;
        assert!(store.live_poll(&guest_session,&private,"unauthorized-private",63).is_err());
        let page=store.pdi_v3_pull(&receiver,&NativeFixture,&PdiRelayPullV3 {scope:binding.scope(),cursor:None,limit:40},Some(&binding),64).unwrap();
        let direct=page.events.iter().find(|issued|issued.event.conversation.id==private).unwrap();
        store.pdi_v3_ack(&receiver,&NativeFixture,&PdiRelayAckV3 {deliveries:vec![direct.delivery.clone()]},Some(&binding),65).unwrap();
        let pending=server_reader(&store,&owner_session,&private);
        store.pdi_v3_ai_publish(&receiver,&NativeFixture,&relay_publication("server-private-live",direct),Some(&binding),66).unwrap();
        assert_server_row(&mut observer,&pending.join().unwrap().unwrap().event.unwrap(),&workspace,&private,&relay_actor);
    }));
    manager.stop(yichen_runtime::StopReason::ApplicationShutdown).unwrap();
    if let Err(error)=outcome {std::panic::resume_unwind(error);}
}
