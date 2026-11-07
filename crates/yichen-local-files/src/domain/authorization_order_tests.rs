use super::*;
use std::cell::Cell;
use yichen_server::{ServerAuthorizationCatalog, ServerFileAuthorizationTarget, ServerFileRootDefinition};

fn actor() -> TrustedFileActor {
    TrustedFileActor::ServerMember { workspace_id: "workspace".into(), session_id: "session".into(),
        member_id: "member".into(), device_id: "device".into(), connection_epoch: 1 }
}
fn anchor(value: char) -> String { format!("loc:{}:0000000000000001", value.to_string().repeat(64)) }
fn target() -> FileAuthorizationTarget {
    FileAuthorizationTarget { root_id: "source".into(), root_security_generation: 1, definition_version: 1,
        directory_anchor: anchor('b'), ancestor_anchors: [anchor('a')].into() }
}
fn rule(id: &str, directory_anchor: String, allow: Vec<ServerFileAction>, deny: Vec<ServerFileAction>)
    -> ServerFileAuthorizationRule {
    ServerFileAuthorizationRule { rule_id: id.into(), root_id: "source".into(), root_security_generation: 1,
        definition_version: 1, directory_anchor, include_descendants: true, allow, deny }
}

#[derive(Clone)]
struct Snapshot {
    key: String,
    revision: u64,
    catalog: ServerAuthorizationCatalog,
    policy: ServerAuthorizationSnapshot,
}
impl LocalFileActionSnapshot for Snapshot {
    fn revision_key(&self) -> &str { &self.key }
    fn decision(&self, target: &FileAuthorizationTarget, action: ServerFileAction)
        -> Result<ServerFileActionDecision, FileError> {
        Ok(self.catalog.file_decision(&self.policy, &ServerFileAuthorizationTarget {
            root_id: target.root_id.clone(), root_security_generation: target.root_security_generation,
            definition_version: target.definition_version, directory_anchor: target.directory_anchor.clone(),
            ancestor_anchors: target.ancestor_anchors.clone(),
        }, action))
    }
    fn authorize(&self, target: &FileAuthorizationTarget, action: ServerFileAction)
        -> Result<FileAuthorizationStamp, FileError> {
        if self.decision(target, action)? != ServerFileActionDecision::Allow { return Err(FileError::Denied); }
        Ok(FileAuthorizationStamp { member_revision: self.revision })
    }
}
struct State {
    actor: TrustedFileActor,
    active: bool,
    snapshots: bool,
    snapshot: Snapshot,
}
struct Authorization(Mutex<State>);
impl Authorization {
    fn new(rules: Vec<ServerFileAuthorizationRule>) -> Self {
        Self(Mutex::new(State { actor: actor(), active: true, snapshots: true, snapshot: Snapshot {
            key: "current-source-and-member-7".into(), revision: 7,
            catalog: ServerAuthorizationCatalog::new(vec![], vec![ServerFileRootDefinition {
                root_id: "source".into(), security_generation: 1, definition_version: 1, published: true,
                directory_anchors: [anchor('a'), anchor('b'), anchor('c')].into(),
            }]).unwrap(),
            policy: ServerAuthorizationSnapshot { schema_version: 1, grants: vec![], file_rules: rules },
        } }))
    }
    fn allowing(action: ServerFileAction) -> Self {
        Self::new(vec![rule("deep-allow", anchor('b'), vec![action], vec![])])
    }
    fn current(&self, actor: &TrustedFileActor) -> Result<Snapshot, FileError> {
        let state = self.0.lock().unwrap();
        if !state.active || &state.actor != actor { return Err(FileError::Denied); }
        Ok(state.snapshot.clone())
    }
}
impl LocalFileAuthorizationPort for Authorization {
    fn authorize(&self, actor: &TrustedFileActor, target: &FileAuthorizationTarget, action: ServerFileAction)
        -> Result<FileAuthorizationStamp, FileError> {
        self.current(actor)?.authorize(target, action)
    }
    fn action_snapshot(&self, actor: &TrustedFileActor) -> Result<Option<Arc<dyn LocalFileActionSnapshot>>, FileError> {
        let snapshot = self.current(actor)?;
        Ok(self.0.lock().unwrap().snapshots.then(|| Arc::new(snapshot) as Arc<dyn LocalFileActionSnapshot>))
    }
    fn fenced_effect(&self, _actor: &TrustedFileActor,
        _checks: &[(FileAuthorizationTarget, ServerFileAction, FileAuthorizationStamp)],
        _effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>)
        -> Result<LocalFileEffectReceipt, FileError> {
        Err(FileError::Unavailable)
    }
}

#[test]
fn known_action_denial_prevents_the_production_qualification_closure() {
    for action in [ServerFileAction::List, ServerFileAction::CreateFile, ServerFileAction::ModifyExisting] {
        for rules in [vec![], vec![rule("deny", anchor('b'), vec![], vec![action])],
            vec![rule("deep-allow", anchor('b'), vec![action], vec![]),
                rule("ancestor-deny", anchor('a'), vec![], vec![action])]] {
            let authorization = Authorization::new(rules);
            let native = Cell::new(0);
            let result = qualify_known_file_action(&authorization, &actor(), target(), action, |_| {
                native.set(native.get() + 1);
                Ok(((), target()))
            }).map(|(result, _)| result);
            assert_eq!(result, Err(FileError::Denied));
            assert_eq!(native.get(), 0, "denied {action:?} never enters native qualification");
        }
    }
}

#[test]
fn deep_list_allow_keeps_necessary_route_proof_without_ancestor_or_body_grants() {
    let authorization = Authorization::allowing(ServerFileAction::List);
    let native = Cell::new(0);
    let result = qualify_known_file_action(&authorization, &actor(), target(), ServerFileAction::List, |qualified| {
        let snapshot = qualified.snapshot.as_deref().unwrap();
        let parent = FileAuthorizationTarget { directory_anchor: anchor('a'), ancestor_anchors: BTreeSet::new(), ..target() };
        assert_eq!(snapshot.decision(&parent, ServerFileAction::List)?, ServerFileActionDecision::NoGrant);
        for action in [ServerFileAction::ReadPreview, ServerFileAction::Download, ServerFileAction::CreateFile] {
            assert_eq!(snapshot.decision(&qualified.target, action)?, ServerFileActionDecision::NoGrant);
        }
        native.set(native.get() + 1);
        Ok(("real qualified directory", target()))
    }).map(|(result, _)| result);
    assert_eq!(result, Ok("real qualified directory"));
    assert_eq!(native.get(), 1);

    let parent = FileAuthorizationTarget { directory_anchor: anchor('a'), ancestor_anchors: BTreeSet::new(), ..target() };
    let result = qualify_known_file_action(&authorization, &actor(), parent, ServerFileAction::List, |_| {
        native.set(native.get() + 1);
        Ok(((), target()))
    }).map(|(result, _)| result);
    assert_eq!(result, Err(FileError::Denied), "entering the parent needs its own List, not the child's grant");
    assert_eq!(native.get(), 1);
}

#[test]
fn allowed_known_action_still_requires_real_entity_and_unchanged_target() {
    let authorization = Authorization::allowing(ServerFileAction::List);
    for failure in [FileError::StaleReference, FileError::Conflict, FileError::Unavailable] {
        let native = Cell::new(0);
        let result = qualify_known_file_action(&authorization, &actor(), target(), ServerFileAction::List, |_| {
            native.set(native.get() + 1);
            Err::<((), FileAuthorizationTarget), _>(failure)
        }).map(|(result, _)| result);
        assert_eq!(result, Err(failure));
        assert_eq!(native.get(), 1);
    }
    for field in 0..5 {
        let result = qualify_known_file_action(&authorization, &actor(), target(), ServerFileAction::List, |_| {
            let mut actual = target();
            match field {
                0 => actual.root_id = "other-root".into(),
                1 => actual.root_security_generation += 1,
                2 => actual.definition_version += 1,
                3 => actual.directory_anchor = anchor('c'),
                _ => { actual.ancestor_anchors.insert(anchor('c')); }
            }
            Ok(((), actual))
        }).map(|(result, _)| result);
        assert_eq!(result, Err(FileError::StaleReference));
    }
}

#[test]
fn known_action_qualification_never_releases_after_policy_or_actor_changes() {
    for change in 0..6 {
        let authorization = Authorization::allowing(ServerFileAction::List);
        let result = qualify_known_file_action(&authorization, &actor(), target(), ServerFileAction::List, |_| {
            let mut state = authorization.0.lock().unwrap();
            match change {
                0 => state.snapshot.key = "new-source-or-policy".into(),
                1 => state.snapshot.revision += 1,
                2 => state.snapshot.policy.file_rules.clear(),
                3 => state.active = false,
                4 => state.actor = TrustedFileActor::ServerMember { connection_epoch: 2,
                    workspace_id: "workspace".into(), session_id: "replacement-session".into(),
                    member_id: "member".into(), device_id: "device".into() },
                _ => state.snapshots = false,
            }
            Ok(((), target()))
        }).map(|(result, _)| result);
        assert_eq!(result, Err(if matches!(change, 2..=4) { FileError::Denied } else { FileError::Conflict }));
    }
}

#[test]
fn inactive_or_foreign_actor_never_enters_qualification_and_fallback_keeps_postcheck() {
    let authorization = Authorization::allowing(ServerFileAction::CreateFile);
    let native = Cell::new(0);
    authorization.0.lock().unwrap().active = false;
    let result = qualify_known_file_action(&authorization, &actor(), target(), ServerFileAction::CreateFile, |_| {
        native.set(native.get() + 1);
        Ok(((), target()))
    }).map(|(result, _)| result);
    assert_eq!(result, Err(FileError::Denied));
    assert_eq!(native.get(), 0);

    {
        let mut state = authorization.0.lock().unwrap();
        state.active = true;
        state.snapshots = false;
    }
    let foreign = TrustedFileActor::LocalOwner { owner_id: "other".into(), personal_workspace_id: "personal".into(), device_id: "device".into() };
    let result = qualify_known_file_action(&authorization, &foreign, target(), ServerFileAction::CreateFile, |_| {
        native.set(native.get() + 1);
        Ok(((), target()))
    }).map(|(result, _)| result);
    assert_eq!(result, Err(FileError::Denied));
    assert_eq!(native.get(), 0);
    let result = qualify_known_file_action(&authorization, &actor(), target(), ServerFileAction::CreateFile, |_| {
        native.set(native.get() + 1);
        authorization.0.lock().unwrap().snapshot.policy.file_rules.clear();
        Ok(((), target()))
    }).map(|(result, _)| result);
    assert_eq!(result, Err(FileError::Denied));
    assert_eq!(native.get(), 1);
}
