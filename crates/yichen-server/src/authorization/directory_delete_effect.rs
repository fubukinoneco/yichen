use super::*;

pub(super) fn with_effect<T, E>(
    store: &PostgresServerAuthorizationStore,
    context: &SharedMemberContext,
    expected_member: &str,
    expected_device: &str,
    source: &ServerFileAuthorizationTarget,
    expected_revision: u64,
    now: u64,
    effect: impl FnOnce(&ServerMemberAuthorization, &ServerAuthorizationCatalog)
        -> std::result::Result<T, E>,
) -> std::result::Result<T, ServerAuthorizedEffectError<E>> {
    let mut client = store.client.lock().map_err(|_| {
        ServerAuthorizedEffectError::Authorization(ServerAuthorizationError::Unavailable)
    })?;
    let mut tx = client.transaction()
        .map_err(|error| ServerAuthorizedEffectError::Authorization(db(error)))?;
    let member = store.baseline_fence(&mut tx, context, expected_revision,
        ServerSharedBaseline::SharedQueueView, now)
        .map_err(ServerAuthorizedEffectError::Authorization)?;
    require_file_session_identity(&mut tx, context, &format!("member:{}", member.member_id),
        expected_member, expected_device).map_err(ServerAuthorizedEffectError::Authorization)?;
    let catalog = current_catalog(&mut tx, &context.workspace_id)
        .map_err(ServerAuthorizedEffectError::Authorization)?;
    if !catalog.permits_directory_delete_inheritance(&member.snapshot, source) {
        return Err(ServerAuthorizedEffectError::Authorization(ServerAuthorizationError::Denied));
    }
    let result = effect(&member, &catalog).map_err(ServerAuthorizedEffectError::Effect)?;
    tx.commit().map_err(|_| ServerAuthorizedEffectError::EffectUncertain)?;
    Ok(result)
}

impl ServerAuthorizationCatalog {
    /// An exact-only historical allow is not proof for unregistered children.
    /// Current folder rules inherit; explicit source/ancestor deny still wins.
    pub fn permits_directory_delete_inheritance(&self, snapshot: &ServerAuthorizationSnapshot,
        source: &ServerFileAuthorizationTarget) -> bool {
        if self.file_decision(snapshot, source, ServerFileAction::Delete) != ServerFileActionDecision::Allow {
            return false;
        }
        let Some(root) = self.roots.get(&source.root_id) else { return false; };
        snapshot.file_rules.iter().any(|rule| rule.root_id == source.root_id
            && rule.root_security_generation == source.root_security_generation
            && rule.definition_version == source.definition_version
            && root.directory_anchors.contains(&rule.directory_anchor)
            && rule.include_descendants && rule.allow.contains(&ServerFileAction::Delete)
            && (rule.directory_anchor == source.directory_anchor
                || source.ancestor_anchors.contains(&rule.directory_anchor)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog() -> ServerAuthorizationCatalog {
        ServerAuthorizationCatalog { roots: [("root".into(), ServerFileRootDefinition {
            root_id: "root".into(), security_generation: 1, definition_version: 1, published: true,
            directory_anchors: ["parent".into(), "source".into(), "child".into()].into() })].into(),
            permissions: BTreeMap::new() }
    }
    fn rule(anchor: &str, allow: bool, descendants: bool) -> ServerFileAuthorizationRule {
        ServerFileAuthorizationRule { rule_id: format!("rule-{anchor}"), root_id: "root".into(),
            root_security_generation: 1, definition_version: 1, directory_anchor: anchor.into(),
            include_descendants: descendants, allow: if allow { vec![ServerFileAction::Delete] } else { vec![] },
            deny: if allow { vec![] } else { vec![ServerFileAction::Delete] } }
    }
    #[test]
    fn exact_allow_is_not_whole_directory_delete_and_ancestor_deny_wins() {
        let catalog = catalog();
        let source = ServerFileAuthorizationTarget { root_id: "root".into(), root_security_generation: 1,
            definition_version: 1, directory_anchor: "source".into(), ancestor_anchors: ["parent".into()].into() };
        let mut member = ServerAuthorizationSnapshot { schema_version: 1, grants: vec![],
            file_rules: vec![rule("source", true, false)] };
        assert!(catalog.permits_file(&member, &source, ServerFileAction::Delete));
        assert!(!catalog.permits_directory_delete_inheritance(&member, &source));
        member.file_rules[0].include_descendants = true;
        assert!(catalog.permits_directory_delete_inheritance(&member, &source));
        member.file_rules.push(rule("parent", false, false));
        assert!(!catalog.permits_directory_delete_inheritance(&member, &source));
        member.file_rules = vec![rule("parent", true, true), rule("child", false, true)];
        assert!(catalog.permits_directory_delete_inheritance(&member, &source));
        let child = ServerFileAuthorizationTarget { directory_anchor: "child".into(),
            ancestor_anchors: ["parent".into(), "source".into()].into(), ..source.clone() };
        assert_eq!(catalog.file_decision(&member, &child, ServerFileAction::Delete), ServerFileActionDecision::ExplicitDeny);
    }
}
