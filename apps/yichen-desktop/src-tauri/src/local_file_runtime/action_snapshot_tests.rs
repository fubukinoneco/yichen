use super::*;
use yichen_contracts::{ServerAuthorizationCopyKind, ServerAuthorizationCopyOrigin,
    ServerAuthorizationSnapshot, ServerFileAuthorizationRule};

#[test]
fn current_directory_snapshot_keeps_candidate_scope_and_explicit_ancestor_denial() {
    let anchor = |digit: char| format!("loc:{}:{:016x}", digit.to_string().repeat(64), 1);
    let parent = anchor('a');
    let child = anchor('b');
    let unrelated = anchor('c');
    let root = ServerFileRootDefinition { root_id: "fixture-root".into(), security_generation: 1,
        definition_version: 1, published: true,
        directory_anchors: BTreeSet::from([parent.clone(), child.clone(), unrelated.clone()]) };
    let rule = |id: &str, directory_anchor: String, allow: Vec<ServerFileAction>, deny: Vec<ServerFileAction>| {
        ServerFileAuthorizationRule { rule_id: id.into(), root_id: root.root_id.clone(),
            root_security_generation: 1, definition_version: 1, directory_anchor,
            // Current loc rules always inherit; a non-inheriting loc is not a candidate.
            include_descendants: true, allow, deny }
    };
    let snapshot = ServerAuthorizationSnapshot { file_rules: vec![
        rule("child-list", child.clone(), vec![ServerFileAction::List], vec![]),
        rule("parent-deny", parent.clone(), vec![], vec![ServerFileAction::List]),
        rule("unrelated-download", unrelated.clone(), vec![ServerFileAction::Download], vec![]),
    ], ..Default::default() };
    snapshot.validate().unwrap();
    let member = ServerMemberAuthorization { member_id: "1".repeat(32), group_id: "member".into(), revision: 7,
        snapshot, copy_origin: ServerAuthorizationCopyOrigin { kind: ServerAuthorizationCopyKind::Join,
            group_id: "member".into(), template_revision: 1, operation_id: "fixture-join".into() } };
    let policy = NativeActionSnapshot { key: "fixture-current".into(), member: Some(member),
        catalog: Some(ServerAuthorizationCatalog::new(vec![], vec![root]).unwrap()) };
    let candidates = policy.list_candidates().unwrap();
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].directory_anchors, BTreeSet::from([child.clone()]),
        "candidate inventory is only this member's current List-allow bindings");
    let target = FileAuthorizationTarget { root_id: "fixture-root".into(), root_security_generation: 1,
        definition_version: 1, directory_anchor: child, ancestor_anchors: BTreeSet::from([parent]) };
    assert_eq!(policy.decision(&target, ServerFileAction::List).unwrap(), ServerFileActionDecision::ExplicitDeny);
    assert_eq!(policy.authorize(&target, ServerFileAction::List), Err(FileError::Denied));
    assert_eq!(policy.decision(&target, ServerFileAction::Download).unwrap(), ServerFileActionDecision::NoGrant);
    let mut current = target;
    current.ancestor_anchors.clear();
    assert_eq!(policy.decision(&current, ServerFileAction::List).unwrap(), ServerFileActionDecision::Allow);
    assert_eq!(policy.authorize(&current, ServerFileAction::List).unwrap().member_revision, 7);
    current.root_security_generation = 2;
    assert_eq!(policy.decision(&current, ServerFileAction::List).unwrap(), ServerFileActionDecision::NoGrant);
    let owner = NativeActionSnapshot { key: "local-current".into(), member: None, catalog: None };
    assert!(owner.list_candidates().is_none());
    assert_eq!(owner.decision(&current, ServerFileAction::List).unwrap(), ServerFileActionDecision::Allow);
}
