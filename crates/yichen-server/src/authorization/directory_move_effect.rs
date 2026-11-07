use super::*;

pub(super) fn with_effect<T, E>(
    store: &PostgresServerAuthorizationStore,
    context: &SharedMemberContext,
    expected_member: &str,
    expected_device: &str,
    source: &ServerFileAuthorizationTarget,
    parent: &ServerFileAuthorizationTarget,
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
    if !catalog.permits_directory_move_inheritance(&member.snapshot, source)
        || !catalog.permits_file(&member.snapshot, parent, ServerFileAction::MoveRename)
    {
        return Err(ServerAuthorizedEffectError::Authorization(ServerAuthorizationError::Denied));
    }
    let result = effect(&member, &catalog).map_err(ServerAuthorizedEffectError::Effect)?;
    tx.commit().map_err(|_| ServerAuthorizedEffectError::EffectUncertain)?;
    Ok(result)
}

impl ServerAuthorizationCatalog {
    /// Exact-only historical grants do not cover an unregistered child. This
    /// is still the same MoveRename action, not permission to read or delete.
    pub fn permits_directory_move_inheritance(&self, snapshot: &ServerAuthorizationSnapshot,
        source: &ServerFileAuthorizationTarget) -> bool {
        if self.file_decision(snapshot, source, ServerFileAction::MoveRename)
            != ServerFileActionDecision::Allow
        {
            return false;
        }
        let Some(root) = self.roots.get(&source.root_id) else { return false; };
        snapshot.file_rules.iter().any(|rule| rule.root_id == source.root_id
            && rule.root_security_generation == source.root_security_generation
            && rule.definition_version == source.definition_version
            && root.directory_anchors.contains(&rule.directory_anchor)
            && rule.include_descendants && rule.allow.contains(&ServerFileAction::MoveRename)
            && (rule.directory_anchor == source.directory_anchor
                || source.ancestor_anchors.contains(&rule.directory_anchor)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(anchor: &str, descendants: bool, allow: bool) -> ServerFileAuthorizationRule {
        ServerFileAuthorizationRule {
            rule_id: format!("rule-{anchor}"), root_id: "source-root".into(),
            root_security_generation: 1, definition_version: 1,
            directory_anchor: anchor.into(), include_descendants: descendants,
            allow: if allow { vec![ServerFileAction::MoveRename] } else { vec![] },
            deny: if allow { vec![] } else { vec![ServerFileAction::MoveRename] },
        }
    }

    #[test]
    fn move_inheritance_uses_only_move_and_keeps_exact_grants_and_descendant_denies_distinct() {
        let catalog = ServerAuthorizationCatalog {
            permissions: BTreeMap::new(),
            roots: [("source-root".into(), ServerFileRootDefinition {
                root_id: "source-root".into(), security_generation: 1, definition_version: 1,
                published: true, directory_anchors: ["ancestor".into(), "source".into(), "protected".into()].into(),
            })].into(),
        };
        let source = ServerFileAuthorizationTarget { root_id: "source-root".into(),
            root_security_generation: 1, definition_version: 1, directory_anchor: "source".into(),
            ancestor_anchors: ["ancestor".into()].into() };
        let child = ServerFileAuthorizationTarget { directory_anchor: "protected".into(),
            ancestor_anchors: ["ancestor".into(), "source".into()].into(), ..source.clone() };
        let mut snapshot = ServerAuthorizationSnapshot { schema_version: 1, grants: vec![],
            file_rules: vec![rule("source", false, true)] };
        assert!(catalog.permits_file(&snapshot, &source, ServerFileAction::MoveRename));
        assert!(!catalog.permits_directory_move_inheritance(&snapshot, &source));
        snapshot.file_rules[0].include_descendants = true;
        assert!(catalog.permits_directory_move_inheritance(&snapshot, &source));
        for action in [ServerFileAction::Delete, ServerFileAction::Download, ServerFileAction::CreateFile] {
            assert!(!catalog.permits_file(&snapshot, &source, action));
        }
        snapshot.file_rules.push(rule("protected", true, false));
        assert!(catalog.permits_directory_move_inheritance(&snapshot, &source));
        assert_eq!(catalog.file_decision(&snapshot, &child, ServerFileAction::MoveRename),
            ServerFileActionDecision::ExplicitDeny);
        snapshot.file_rules.push(rule("ancestor", false, false));
        assert!(!catalog.permits_directory_move_inheritance(&snapshot, &source));
        snapshot.file_rules = vec![rule("ancestor", true, true)];
        assert!(catalog.permits_directory_move_inheritance(&snapshot, &source));
        snapshot.file_rules[0].root_security_generation = 2;
        assert!(!catalog.permits_directory_move_inheritance(&snapshot, &source));
    }
}
