//! Shared-member authorization only. Local personal operations never use these snapshots.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use postgres::{Client, GenericClient, Transaction};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use yichen_contracts::*;
pub use yichen_contracts::{ServerAuthorizationMigrationMapping, ServerAuthorizationMigrationPlan};

mod directory_delete_effect;
mod directory_move_effect;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerAuthorizationError {
    InvalidInput,
    Denied,
    Conflict,
    NotInitialized,
    NotFound,
    Unavailable,
    DatabaseFailure,
    CorruptRecord,
    GroupNotEmpty,
    LimitExceeded,
    IdempotencyConflict,
}
impl std::fmt::Display for ServerAuthorizationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "shared authorization: {self:?}")
    }
}
impl std::error::Error for ServerAuthorizationError {}
#[derive(Debug)]
pub enum ServerAuthorizedEffectError<E> {
    Authorization(ServerAuthorizationError),
    Effect(E),
    EffectUncertain,
}
type Result<T> = std::result::Result<T, ServerAuthorizationError>;

/// Construct only at a trusted local host boundary, never from a wire payload.
#[derive(Debug, Clone)]
pub struct TrustedLocalOwnerContext {
    workspace_id: String,
    person_id: String,
    device_id: String,
}
impl TrustedLocalOwnerContext {
    pub fn from_trusted_host(
        workspace_id: String,
        person_id: String,
        device_id: String,
    ) -> Result<Self> {
        hex(&workspace_id, 32)?;
        hex(&person_id, 64)?;
        hex(&device_id, 32)?;
        Ok(Self {
            workspace_id,
            person_id,
            device_id,
        })
    }
}

/// Session id is resolved against the server database on every use.
#[derive(Debug, Clone)]
pub struct SharedMemberContext {
    workspace_id: String,
    session_id: String,
}
impl SharedMemberContext {
    pub fn from_authenticated_session(workspace_id: String, session_id: String) -> Result<Self> {
        hex(&workspace_id, 32)?;
        hex(&session_id, 32)?;
        Ok(Self {
            workspace_id,
            session_id,
        })
    }
}

#[derive(Debug, Clone)]
pub enum ServerAuthorizationActor {
    LocalOwner(TrustedLocalOwnerContext),
    SharedMember(SharedMemberContext),
}
impl ServerAuthorizationActor {
    pub fn workspace_id(&self) -> &str {
        match self {
            Self::LocalOwner(c) => &c.workspace_id,
            Self::SharedMember(c) => &c.workspace_id,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerPermissionDefinition {
    pub permission_id: String,
    #[serde(default)]
    pub display_name: Option<String>,
    pub definition_version: u64,
    pub security_epoch: u64,
    pub trusted_provider_id: String,
    pub security_definition_id: String,
    pub published: bool,
    pub adapter_available: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerFileRootDefinition {
    pub root_id: String,
    pub security_generation: u64,
    pub definition_version: u64,
    pub published: bool,
    /// Only on-demand authorization-editor anchors, never an enumerated tree.
    pub directory_anchors: BTreeSet<String>,
}

/// Only a complete file-owner projection can change the same-generation child
/// set. Legacy root-only refreshes preserve that set without adding old IDs.
pub enum ServerPublishedRootsUpdate {
    Complete(Vec<ServerFileRootDefinition>),
    Partial(Vec<ServerFileRootDefinition>),
}
fn retain_partial_anchors(roots: &mut [ServerFileRootDefinition], current: &ServerAuthorizationCatalog) {
    for root in roots {
        if let Some(previous) = current.roots.get(&root.root_id)
            .filter(|previous| previous.security_generation == root.security_generation
                && previous.definition_version == root.definition_version)
        { root.directory_anchors = previous.directory_anchors.clone(); }
    }
}

/// Registry entries must be derived from trusted provider/publication state.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerAuthorizationCatalog {
    permissions: BTreeMap<String, ServerPermissionDefinition>,
    roots: BTreeMap<String, ServerFileRootDefinition>,
}
impl ServerAuthorizationCatalog {
    /// Current trusted publication targets from an already-qualified snapshot.
    /// This is not a mutable registry or a manager metadata authorization port.
    pub fn published_file_roots(&self) -> impl Iterator<Item = &ServerFileRootDefinition> {
        self.roots.values().filter(|root| root.published)
    }

    /// Finite current rules from this member's own snapshot, not every catalog
    /// anchor or the authorization editor's inventory.
    pub fn list_file_candidates(&self, snapshot: &ServerAuthorizationSnapshot) -> Vec<ServerFileRootDefinition> {
        if snapshot.validate().is_err() { return Vec::new(); }
        let mut roots: BTreeMap<String, ServerFileRootDefinition> = BTreeMap::new();
        for rule in &snapshot.file_rules {
            if !rule.allow.contains(&ServerFileAction::List) || self.validate_file_rule_binding(rule).is_err() { continue; }
            let root = &self.roots[&rule.root_id];
            roots.entry(root.root_id.clone()).or_insert_with(|| ServerFileRootDefinition {
                directory_anchors: BTreeSet::new(), ..root.clone()
            }).directory_anchors.insert(rule.directory_anchor.clone());
        }
        roots.into_values().collect()
    }
    pub fn new(
        registrations: Vec<ServerPermissionDefinition>,
        roots: Vec<ServerFileRootDefinition>,
    ) -> Result<Self> {
        let mut permissions = BTreeMap::new();
        for id in [
            SERVER_AUTHORIZATION_MODIFY,
            SERVER_RESOURCE_MANAGE,
            SERVER_FORUM_MANAGE,
            SERVER_TRANSFER_VIEW_OWNER,
        ] {
            permissions.insert(
                id.into(),
                ServerPermissionDefinition {
                    permission_id: id.into(),
                    display_name: None,
                    definition_version: 1,
                    security_epoch: 1,
                    trusted_provider_id: "yichen.builtin".into(),
                    security_definition_id: id.into(),
                    published: id == SERVER_AUTHORIZATION_MODIFY,
                    adapter_available: id == SERVER_AUTHORIZATION_MODIFY,
                },
            );
        }
        let mut registered = BTreeSet::new();
        for definition in registrations {
            identifier(&definition.permission_id)?;
            identifier(&definition.trusted_provider_id)?;
            identifier(&definition.security_definition_id)?;
            if !permissions.contains_key(&definition.permission_id) {
                let Some(component) = definition
                    .permission_id
                    .strip_prefix("component:")
                    .and_then(|id| id.strip_suffix(":use"))
                else {
                    return Err(ServerAuthorizationError::InvalidInput);
                };
                if component.is_empty() || component.contains(':') {
                    return Err(ServerAuthorizationError::InvalidInput);
                }
            }
            if definition.definition_version == 0
                || definition.security_epoch == 0
                || !registered.insert(definition.permission_id.clone())
            {
                return Err(ServerAuthorizationError::InvalidInput);
            }
            if definition.permission_id == SERVER_AUTHORIZATION_MODIFY
                && (definition.definition_version != 1
                    || definition.security_epoch != 1
                    || definition.trusted_provider_id != "yichen.builtin"
                    || definition.security_definition_id != SERVER_AUTHORIZATION_MODIFY
                    || !definition.published
                    || !definition.adapter_available)
            {
                return Err(ServerAuthorizationError::InvalidInput);
            }
            permissions.insert(definition.permission_id.clone(), definition);
        }
        let mut root_map = BTreeMap::new();
        for root in roots {
            identifier(&root.root_id)?;
            if root.security_generation == 0
                || root.definition_version == 0
                || root_map.contains_key(&root.root_id)
            {
                return Err(ServerAuthorizationError::InvalidInput);
            }
            for anchor in &root.directory_anchors {
                identifier(anchor)?;
            }
            root_map.insert(root.root_id.clone(), root);
        }
        Ok(Self {
            permissions,
            roots: root_map,
        })
    }

    pub fn definitions(&self) -> Vec<ServerPermissionDefinition> {
        self.permissions.values().cloned().collect()
    }

    pub fn validate_snapshot(&self, snapshot: &ServerAuthorizationSnapshot) -> Result<()> {
        self.validate_template_copy(snapshot)?;
        for rule in &snapshot.file_rules {
            self.validate_file_rule_binding(rule)?;
        }
        Ok(())
    }

    // Copying a trusted stored template preserves invalid directory references
    // as inert history. Current catalog membership still gates every use.
    fn validate_template_copy(&self, snapshot: &ServerAuthorizationSnapshot) -> Result<()> {
        snapshot
            .validate()
            .map_err(|_| ServerAuthorizationError::InvalidInput)?;
        for grant in &snapshot.grants {
            let definition = self
                .permissions
                .get(&grant.permission_id)
                .ok_or(ServerAuthorizationError::Denied)?;
            if grant.definition_version != definition.definition_version
                || grant.security_epoch != definition.security_epoch
            {
                return Err(ServerAuthorizationError::Denied);
            }
        }
        Ok(())
    }

    fn validate_snapshot_update(
        &self,
        before: &ServerAuthorizationSnapshot,
        after: &ServerAuthorizationSnapshot,
    ) -> Result<()> {
        self.validate_template_copy(after)?;
        let previous: BTreeMap<_, _> = before.file_rules.iter()
            .map(|rule| (rule.rule_id.as_str(), rule)).collect();
        for rule in &after.file_rules {
            if previous.get(rule.rule_id.as_str()).is_some_and(|old| same_file_rule(old, rule)) {
                continue;
            }
            self.validate_file_rule_binding(rule)?;
        }
        Ok(())
    }

    fn validate_file_rule_binding(&self, rule: &ServerFileAuthorizationRule) -> Result<()> {
        let root = self.roots.get(&rule.root_id).ok_or(ServerAuthorizationError::Denied)?;
        if !root.published
            || root.security_generation != rule.root_security_generation
            || root.definition_version != rule.definition_version
            || !root.directory_anchors.contains(&rule.directory_anchor)
            || (rule.directory_anchor.starts_with("loc:") && !rule.include_descendants)
        {
            return Err(ServerAuthorizationError::Denied);
        }
        Ok(())
    }

    pub fn permits(&self, snapshot: &ServerAuthorizationSnapshot, permission_id: &str) -> bool {
        if snapshot.validate().is_err() {
            return false;
        }
        self.permissions
            .get(permission_id)
            .is_some_and(|definition| {
                definition.published
                    && definition.adapter_available
                    && snapshot.grants.iter().any(|grant| {
                        grant.permission_id == permission_id
                            && grant.definition_version == definition.definition_version
                            && grant.security_epoch == definition.security_epoch
                    })
            })
    }

    /// Ancestors are trusted directory identities resolved by the file owner, not path strings.
    pub fn permits_file(
        &self,
        snapshot: &ServerAuthorizationSnapshot,
        target: &ServerFileAuthorizationTarget,
        action: ServerFileAction,
    ) -> bool {
        self.file_decision(snapshot, target, action) == ServerFileActionDecision::Allow
    }

    pub fn file_decision(
        &self,
        snapshot: &ServerAuthorizationSnapshot,
        target: &ServerFileAuthorizationTarget,
        action: ServerFileAction,
    ) -> ServerFileActionDecision {
        if snapshot.validate().is_err() {
            return ServerFileActionDecision::NoGrant;
        }
        let Some(root) = self.roots.get(&target.root_id) else {
            return ServerFileActionDecision::NoGrant;
        };
        if !root.published
            || root.security_generation != target.root_security_generation
            || root.definition_version != target.definition_version
        {
            return ServerFileActionDecision::NoGrant;
        }
        let mut allowed = false;
        for rule in &snapshot.file_rules {
            if rule.root_id != target.root_id
                || rule.root_security_generation != target.root_security_generation
                || rule.definition_version != target.definition_version
                || !root.directory_anchors.contains(&rule.directory_anchor)
                || (rule.directory_anchor.starts_with("loc:") && !rule.include_descendants)
            {
                continue;
            }
            let matches = rule.directory_anchor == target.directory_anchor
                || (rule.include_descendants
                    && target.ancestor_anchors.contains(&rule.directory_anchor));
            if rule.deny.contains(&action) && (matches
                || target.ancestor_anchors.contains(&rule.directory_anchor)) {
                return ServerFileActionDecision::ExplicitDeny;
            }
            if matches {
                allowed |= rule.allow.contains(&action);
            }
        }
        if allowed { ServerFileActionDecision::Allow } else { ServerFileActionDecision::NoGrant }
    }
}

fn merge_catalog(
    previous: &ServerAuthorizationCatalog,
    mut next: ServerAuthorizationCatalog,
) -> Result<ServerAuthorizationCatalog> {
    for (id, old) in &previous.permissions {
        match next.permissions.get(id) {
            Some(new) => {
                let changed_security = old.trusted_provider_id != new.trusted_provider_id
                    || old.security_definition_id != new.security_definition_id
                    || old.definition_version != new.definition_version;
                let restoring_component = id.starts_with("component:")
                    && (!old.published || !old.adapter_available)
                    && new.published
                    && new.adapter_available;
                if new.security_epoch < old.security_epoch
                    || ((changed_security || restoring_component)
                        && new.security_epoch <= old.security_epoch)
                {
                    return Err(ServerAuthorizationError::Conflict);
                }
            }
            None => {
                let mut tombstone = old.clone();
                tombstone.published = false;
                tombstone.adapter_available = false;
                next.permissions.insert(id.clone(), tombstone);
            }
        }
    }
    for (id, old) in &previous.roots {
        match next.roots.get(id) {
            Some(new)
                if new.security_generation < old.security_generation
                    || (new.definition_version != old.definition_version
                        && new.security_generation <= old.security_generation) =>
            {
                return Err(ServerAuthorizationError::Conflict);
            }
            Some(_) => {}
            None => {
                let mut tombstone = old.clone();
                tombstone.published = false;
                next.roots.insert(id.clone(), tombstone);
            }
        }
    }
    Ok(next)
}

#[derive(Debug, Clone)]
pub struct ServerFileAuthorizationTarget {
    pub root_id: String,
    pub root_security_generation: u64,
    pub definition_version: u64,
    pub directory_anchor: String,
    /// File-owner-resolved identities. No field in this type may originate from wire ancestry.
    pub ancestor_anchors: BTreeSet<String>,
}

/// Fixed baseline is deliberately finite; object/domain checks remain mandatory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerSharedBaseline {
    ForumUse,
    MemberConversation,
    SharedQueueView,
    ModStoreViewDownload,
    PixelRoomOwnAndPublicEdit,
}

pub struct PostgresServerAuthorizationStore {
    client: Mutex<Client>,
    catalog: ServerAuthorizationCatalog,
}
impl PostgresServerAuthorizationStore {
    pub fn new(client: Client, catalog: ServerAuthorizationCatalog) -> Self {
        Self {
            client: Mutex::new(client),
            catalog,
        }
    }

    /// Creates empty templates only; never activates or converts existing members.
    pub fn initialize(
        &self,
        owner: &TrustedLocalOwnerContext,
        operation_id: &str,
        trace_id: &str,
        now: u64,
    ) -> Result<ServerAuthorizationWriteReceipt> {
        identifier(operation_id)?;
        identifier(trace_id)?;
        time(now)?;
        let actor = ServerAuthorizationActor::LocalOwner(owner.clone());
        let mut client = self
            .client
            .lock()
            .map_err(|_| ServerAuthorizationError::Unavailable)?;
        let mut tx = client.transaction().map_err(db)?;
        let key = resolve_actor(&mut tx, &actor, now)?;
        // The existing workspace row also serializes first-time initialization.
        tx.query_one(
            "SELECT workspace_id FROM yichen_server.workspaces WHERE workspace_id=$1 FOR UPDATE",
            &[&owner.workspace_id],
        )
        .map_err(db)?;
        let fingerprint = digest(&format!("initialize:{trace_id}"));
        if let Some(receipt) = replay(
            &mut tx,
            &owner.workspace_id,
            operation_id,
            &key,
            &fingerprint,
        )? {
            return Ok(receipt);
        }
        if tx
            .query_opt(
                "SELECT workspace_id FROM yichen_server.authorization_state WHERE workspace_id=$1",
                &[&owner.workspace_id],
            )
            .map_err(db)?
            .is_some()
        {
            return Err(ServerAuthorizationError::Conflict);
        }
        let fresh: bool = tx.query_one("SELECT NOT EXISTS(SELECT 1 FROM yichen_server.members WHERE workspace_id=$1 AND role<>'owner') AND NOT EXISTS(SELECT 1 FROM yichen_server.forum_threads WHERE workspace_id=$1)", &[&owner.workspace_id]).map_err(db)?.get(0);
        tx.execute(
            "INSERT INTO yichen_server.authorization_state VALUES ($1,$2,$3,$4)",
            &[
                &owner.workspace_id,
                &time(now)?,
                &json(&self.catalog)?,
                &fresh,
            ],
        )
        .map_err(db)?;
        for (id, name) in [
            (SERVER_AUTHORIZATION_CORE_GROUP, "核心管理员"),
            (SERVER_AUTHORIZATION_ADMIN_GROUP, "管理员"),
            (SERVER_AUTHORIZATION_USER_GROUP, "普通用户"),
        ] {
            let mut template = ServerAuthorizationSnapshot::default();
            if id == SERVER_AUTHORIZATION_CORE_GROUP {
                template.grants = self
                    .catalog
                    .definitions()
                    .iter()
                    .filter(|d| !d.permission_id.starts_with("component:"))
                    .map(|d| ServerPermissionGrant {
                        permission_id: d.permission_id.clone(),
                        definition_version: d.definition_version,
                        security_epoch: d.security_epoch,
                    })
                    .collect();
            }
            tx.execute(
                "INSERT INTO yichen_server.authorization_groups VALUES($1,$2,$3,1,1,$4)",
                &[&owner.workspace_id, &id, &name, &json(&template)?],
            )
            .map_err(db)?;
        }
        let receipt = ServerAuthorizationWriteReceipt {
            operation_id: operation_id.into(),
            changed: true,
            members: vec![],
            group: None,
        };
        record_operation(
            &mut tx,
            &owner.workspace_id,
            &key,
            operation_id,
            trace_id,
            &fingerprint,
            &receipt,
            &json(&receipt)?,
            now,
        )?;
        tx.commit().map_err(db)?;
        Ok(receipt)
    }

    /// Trusted local publication/registry refresh. All guards read this durable current catalog.
    pub fn refresh_catalog(
        &self,
        owner: &TrustedLocalOwnerContext,
        catalog: ServerAuthorizationCatalog,
        operation_id: &str,
        trace_id: &str,
        now: u64,
    ) -> Result<ServerAuthorizationWriteReceipt> {
        identifier(operation_id)?;
        identifier(trace_id)?;
        time(now)?;
        let mut client = self
            .client
            .lock()
            .map_err(|_| ServerAuthorizationError::Unavailable)?;
        let mut tx = client.transaction().map_err(db)?;
        lock_state(&mut tx, &owner.workspace_id, true)?;
        let key = resolve_actor(
            &mut tx,
            &ServerAuthorizationActor::LocalOwner(owner.clone()),
            now,
        )?;
        let fingerprint = digest(&json(&("catalog", &catalog, trace_id))?);
        if let Some(receipt) = replay(
            &mut tx,
            &owner.workspace_id,
            operation_id,
            &key,
            &fingerprint,
        )? {
            return Ok(receipt);
        }
        let before = current_catalog(&mut tx, &owner.workspace_id)?;
        let next = merge_catalog(&before, catalog)?;
        tx.execute(
            "UPDATE yichen_server.authorization_state SET catalog_json=$2 WHERE workspace_id=$1",
            &[&owner.workspace_id, &json(&next)?],
        )
        .map_err(db)?;
        let receipt = ServerAuthorizationWriteReceipt {
            operation_id: operation_id.into(),
            changed: true,
            members: vec![],
            group: None,
        };
        record_operation(
            &mut tx,
            &owner.workspace_id,
            &key,
            operation_id,
            trace_id,
            &fingerprint,
            &receipt,
            &json(&(before, next))?,
            now,
        )?;
        tx.commit().map_err(db)?;
        Ok(receipt)
    }

    pub fn groups(
        &self,
        actor: &ServerAuthorizationActor,
        now: u64,
    ) -> Result<Vec<ServerAuthorizationGroup>> {
        self.groups_internal(actor, now)
    }

    pub fn reconcile_registered_components(
        &self,
        owner: &TrustedLocalOwnerContext,
        registrations: Vec<ServerPermissionDefinition>,
        now: u64,
    ) -> Result<()> {
        let mut client = self
            .client
            .lock()
            .map_err(|_| ServerAuthorizationError::Unavailable)?;
        let mut exclusive = false;
        loop {
            let mut tx = client.transaction().map_err(db)?;
            lock_state(&mut tx, &owner.workspace_id, exclusive)?;
            let key = resolve_actor(
                &mut tx,
                &ServerAuthorizationActor::LocalOwner(owner.clone()),
                now,
            )?;
            let current = current_catalog(&mut tx, &owner.workspace_id)?;
            let mut definitions: Vec<_> = current
                .definitions()
                .into_iter()
                .filter(|definition| !definition.permission_id.starts_with("component:"))
                .collect();
            for mut registration in registrations.iter().cloned() {
                if !registration.permission_id.starts_with("component:") {
                    return Err(ServerAuthorizationError::InvalidInput);
                }
                if let Some(previous) = current.permissions.get(&registration.permission_id) {
                    let changed = previous.trusted_provider_id != registration.trusted_provider_id
                        || previous.security_definition_id != registration.security_definition_id
                        || previous.definition_version != registration.definition_version
                        || (!previous.adapter_available && registration.adapter_available);
                    registration.security_epoch = if changed {
                        previous
                            .security_epoch
                            .checked_add(1)
                            .ok_or(ServerAuthorizationError::LimitExceeded)?
                    } else {
                        previous.security_epoch
                    };
                }
                definitions.push(registration);
            }
            let requested = ServerAuthorizationCatalog::new(
                definitions,
                current.roots.values().cloned().collect(),
            )?;
            let merged = merge_catalog(&current, requested)?;
            if current.permissions == merged.permissions && current.roots == merged.roots {
                return Ok(());
            }
            if !exclusive {
                // Release the shared transaction before acquiring a write fence;
                // concurrent catalog changes must not deadlock while upgrading.
                // Re-read and recompute under that fence, including owner checks.
                exclusive = true;
                continue;
            }
            let nonce = yichen_identity::IdentityCrypto::new()
                .random_identifier::<16>()
                .map_err(|_| ServerAuthorizationError::Unavailable)?;
            let operation = format!(
                "catalog.{}",
                nonce
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<String>()
            );
            let serialized = json(&merged)?;
            tx.execute(
                "UPDATE yichen_server.authorization_state SET catalog_json=$2 WHERE workspace_id=$1",
                &[&owner.workspace_id, &serialized],
            )
            .map_err(db)?;
            let receipt = ServerAuthorizationWriteReceipt {
                operation_id: operation.clone(),
                changed: true,
                members: vec![],
                group: None,
            };
            record_operation(
                &mut tx,
                &owner.workspace_id,
                &key,
                &operation,
                "authorization.catalog",
                &digest(&serialized),
                &receipt,
                &serialized,
                now,
            )?;
            tx.commit().map_err(db)?;
            return Ok(());
        }
    }

    /// Reconcile only the trusted file-root projection. Component registrations
    /// and all current permission definitions are retained, not tombstoned.
    pub fn reconcile_published_roots(
        &self,
        owner: &TrustedLocalOwnerContext,
        roots: Vec<ServerFileRootDefinition>,
        now: u64,
    ) -> Result<()> {
        let mut client = self.client.lock().map_err(|_| ServerAuthorizationError::Unavailable)?;
        let mut tx = client.transaction().map_err(db)?;
        self.reconcile_published_roots_in_transaction(&mut tx, owner, roots, now)?;
        tx.commit().map_err(db)
    }

    /// The transaction belongs to A1, never the local-file module database.
    pub fn reconcile_published_roots_in_transaction(
        &self,
        tx: &mut Transaction<'_>,
        owner: &TrustedLocalOwnerContext,
        roots: Vec<ServerFileRootDefinition>,
        now: u64,
    ) -> Result<()> {
        self.published_roots_change_fence(tx, owner, now)?;
        let current = current_catalog(tx, &owner.workspace_id)?;
        let requested = ServerAuthorizationCatalog::new(current.definitions(), roots)?;
        let merged = merge_catalog(&current, requested)?;
        if current.permissions == merged.permissions && current.roots == merged.roots {
            return Ok(());
        }
        let nonce = yichen_identity::IdentityCrypto::new().random_identifier::<16>()
            .map_err(|_| ServerAuthorizationError::Unavailable)?;
        let operation = format!("file-roots.{}", nonce.iter().map(|b| format!("{b:02x}")).collect::<String>());
        let serialized = json(&merged)?;
        tx.execute("UPDATE yichen_server.authorization_state SET catalog_json=$2 WHERE workspace_id=$1", &[&owner.workspace_id, &serialized]).map_err(db)?;
        let key = resolve_actor(tx, &ServerAuthorizationActor::LocalOwner(owner.clone()), now)?;
        let receipt = ServerAuthorizationWriteReceipt { operation_id: operation.clone(), changed: true, members: vec![], group: None };
        record_operation(tx, &owner.workspace_id, &key, &operation, "authorization.file-roots", &digest(&serialized), &receipt, &json(&(current, merged))?, now)?;
        Ok(())
    }

    fn groups_internal(
        &self,
        actor: &ServerAuthorizationActor,
        now: u64,
    ) -> Result<Vec<ServerAuthorizationGroup>> {
        let mut client = self
            .client
            .lock()
            .map_err(|_| ServerAuthorizationError::Unavailable)?;
        let mut tx = client.transaction().map_err(db)?;
        lock_state(&mut tx, actor.workspace_id(), false)?;
        let catalog = current_catalog(&mut tx, actor.workspace_id())?;
        require_manager(&mut tx, actor, &catalog, now)?;
        tx.query("SELECT group_id,display_name,revision,template_revision,template_json FROM yichen_server.authorization_groups WHERE workspace_id=$1 ORDER BY group_id", &[&actor.workspace_id()]).map_err(db)?.iter().map(group_row).collect()
    }

    pub fn load_member_authorization(
        &self,
        actor: &ServerAuthorizationActor,
        member_id: &str,
        now: u64,
    ) -> Result<ServerMemberAuthorization> {
        hex(member_id, 32)?;
        let mut client = self
            .client
            .lock()
            .map_err(|_| ServerAuthorizationError::Unavailable)?;
        let mut tx = client.transaction().map_err(db)?;
        lock_state(&mut tx, actor.workspace_id(), false)?;
        let key = resolve_actor(&mut tx, actor, now)?;
        if key != format!("member:{member_id}") {
            let catalog = current_catalog(&mut tx, actor.workspace_id())?;
            require_manager(&mut tx, actor, &catalog, now)?;
        }
        load_member(&mut tx, actor.workspace_id(), member_id)
    }

    /// Only the currently authorized actor can inspect its own operation receipt.
    pub fn lookup_operation_receipt(
        &self,
        actor: &ServerAuthorizationActor,
        operation_id: &str,
        now: u64,
    ) -> Result<Option<ServerAuthorizationWriteReceipt>> {
        identifier(operation_id)?;
        time(now)?;
        let mut client = self
            .client
            .lock()
            .map_err(|_| ServerAuthorizationError::Unavailable)?;
        let mut tx = client.transaction().map_err(db)?;
        let workspace = actor.workspace_id();
        lock_state(&mut tx, workspace, false)?;
        let catalog = current_catalog(&mut tx, workspace)?;
        let key = require_manager(&mut tx, actor, &catalog, now)?;
        let row = tx.query_opt(
            "SELECT actor_key,receipt_json FROM yichen_server.authorization_operations WHERE workspace_id=$1 AND operation_id=$2",
            &[&workspace, &operation_id],
        ).map_err(db)?;
        let Some(row) = row else { return Ok(None) };
        if row.get::<_, String>(0) != key {
            return Err(ServerAuthorizationError::Denied);
        }
        let receipt: ServerAuthorizationWriteReceipt = decode(row.get(1))?;
        if receipt.operation_id != operation_id {
            return Err(ServerAuthorizationError::CorruptRecord);
        }
        Ok(Some(receipt))
    }

    pub fn write(
        &self,
        actor: &ServerAuthorizationActor,
        request: &ServerAuthorizationWriteRequest,
        now: u64,
    ) -> Result<ServerAuthorizationWriteReceipt> {
        let mut client = self
            .client
            .lock()
            .map_err(|_| ServerAuthorizationError::Unavailable)?;
        let mut tx = client.transaction().map_err(db)?;
        let receipt = self.write_in_transaction(&mut tx, actor, request, now)?;
        tx.commit().map_err(db)?;
        Ok(receipt)
    }

    /// Call before any account/member/other domain row lock or mutation. A replay
    /// receipt means the caller must return immediately without repeating domain effects.
    pub fn lock_mutation_scope(
        &self,
        tx: &mut Transaction<'_>,
        actor: &ServerAuthorizationActor,
        request: &ServerAuthorizationWriteRequest,
        now: u64,
    ) -> Result<Option<ServerAuthorizationWriteReceipt>> {
        identifier(&request.operation_id)?;
        identifier(&request.trace_id)?;
        time(now)?;
        let workspace = actor.workspace_id();
        lock_state(tx, workspace, true)?;
        let key = resolve_actor(tx, actor, now)?;
        let catalog = current_catalog(tx, workspace)?;
        require_manager(tx, actor, &catalog, now)?;
        let fingerprint = digest(&json(request)?);
        if let Some(receipt) = replay(tx, workspace, &request.operation_id, &key, &fingerprint)? {
            return Ok(Some(receipt));
        }
        Ok(None)
    }

    /// No outer commit here: activation/join and first snapshot share the caller's
    /// transaction. Authorization changes have an internal rollback savepoint;
    /// the caller must still abort its whole domain transaction on any error.
    pub fn write_in_transaction(
        &self,
        transaction: &mut Transaction<'_>,
        actor: &ServerAuthorizationActor,
        request: &ServerAuthorizationWriteRequest,
        now: u64,
    ) -> Result<ServerAuthorizationWriteReceipt> {
        let mut tx = transaction.transaction().map_err(db)?;
        if let Some(receipt) = self.lock_mutation_scope(&mut tx, actor, request, now)? {
            tx.commit().map_err(db)?;
            return Ok(receipt);
        }
        let workspace = actor.workspace_id();
        let key = actor_key(&mut tx, actor)?;
        let fingerprint = digest(&json(request)?);
        let catalog = current_catalog(&mut tx, workspace)?;
        let before = audit_before(&mut tx, workspace, &request.mutation)?;
        let receipt = self.apply(&mut tx, actor, request, &catalog)?;
        let change = json(&(before, &request.mutation, &receipt))?;
        record_operation(
            &mut tx,
            workspace,
            &key,
            &request.operation_id,
            &request.trace_id,
            &fingerprint,
            &receipt,
            &change,
            now,
        )?;
        tx.commit().map_err(db)?;
        Ok(receipt)
    }

    pub fn preview_overwrite(
        &self,
        actor: &ServerAuthorizationActor,
        group_id: &str,
        preview_id: &str,
        now: u64,
    ) -> Result<ServerAuthorizationOverwritePreview> {
        identifier(group_id)?;
        identifier(preview_id)?;
        if group_id == SERVER_AUTHORIZATION_CORE_GROUP {
            return Err(ServerAuthorizationError::Denied);
        }
        let mut client = self
            .client
            .lock()
            .map_err(|_| ServerAuthorizationError::Unavailable)?;
        let mut tx = client.transaction().map_err(db)?;
        lock_state(&mut tx, actor.workspace_id(), true)?;
        let catalog = current_catalog(&mut tx, actor.workspace_id())?;
        let key = require_manager(&mut tx, actor, &catalog, now)?;
        let group = load_group(&mut tx, actor.workspace_id(), group_id)?;
        let members = group_members(&mut tx, actor.workspace_id(), group_id)?;
        if members.len() > SERVER_AUTHORIZATION_MAX_OVERWRITE_MEMBERS {
            return Err(ServerAuthorizationError::LimitExceeded);
        }
        let preview = ServerAuthorizationOverwritePreview {
            preview_id: preview_id.into(),
            group_id: group_id.into(),
            group_revision: group.revision,
            template_revision: group.template_revision,
            template: group.template,
            members,
        };
        if let Some(row) = tx.query_opt("SELECT actor_key,preview_json FROM yichen_server.authorization_previews WHERE workspace_id=$1 AND preview_id=$2", &[&actor.workspace_id(), &preview_id]).map_err(db)? {
            let existing: ServerAuthorizationOverwritePreview = decode(row.get(1))?;
            if row.get::<_, String>(0) != key || existing != preview { return Err(ServerAuthorizationError::IdempotencyConflict); }
            return Ok(existing);
        }
        tx.execute(
            "INSERT INTO yichen_server.authorization_previews VALUES($1,$2,$3,$4)",
            &[&actor.workspace_id(), &preview_id, &key, &json(&preview)?],
        )
        .map_err(db)?;
        tx.commit().map_err(db)?;
        Ok(preview)
    }

    fn apply(
        &self,
        tx: &mut Transaction<'_>,
        actor: &ServerAuthorizationActor,
        request: &ServerAuthorizationWriteRequest,
        catalog: &ServerAuthorizationCatalog,
    ) -> Result<ServerAuthorizationWriteReceipt> {
        let workspace = actor.workspace_id();
        let owner = matches!(actor, ServerAuthorizationActor::LocalOwner(_));
        let mut receipt = ServerAuthorizationWriteReceipt {
            operation_id: request.operation_id.clone(),
            changed: true,
            members: vec![],
            group: None,
        };
        match &request.mutation {
            ServerAuthorizationMutation::CreateGroup {
                group_id,
                display_name,
                template,
            } => {
                editable_group(group_id)?;
                visible(display_name)?;
                catalog.validate_snapshot(template)?;
                protected_change(owner, &ServerAuthorizationSnapshot::default(), template)?;
                protected_file_change(owner, &ServerAuthorizationSnapshot::default(), template)?;
                if tx.query_opt("SELECT group_id FROM yichen_server.authorization_groups WHERE workspace_id=$1 AND group_id=$2", &[&workspace, &group_id]).map_err(db)?.is_some() { return Err(ServerAuthorizationError::Conflict); }
                if tx.query_opt("SELECT group_id FROM yichen_server.authorization_group_tombstones WHERE workspace_id=$1 AND group_id=$2", &[&workspace, &group_id]).map_err(db)?.is_some() { return Err(ServerAuthorizationError::Conflict); }
                tx.execute(
                    "INSERT INTO yichen_server.authorization_groups VALUES($1,$2,$3,1,1,$4)",
                    &[&workspace, &group_id, &display_name, &json(template)?],
                )
                .map_err(db)?;
                receipt.group = Some(load_group(tx, workspace, group_id)?);
            }
            ServerAuthorizationMutation::RenameGroup {
                group_id,
                expected_revision,
                display_name,
            } => {
                identifier(group_id)?;
                visible(display_name)?;
                let group = load_group(tx, workspace, group_id)?;
                cas(group.revision, *expected_revision)?;
                if group_id == SERVER_AUTHORIZATION_CORE_GROUP && !owner {
                    return Err(ServerAuthorizationError::Denied);
                }
                tx.execute("UPDATE yichen_server.authorization_groups SET display_name=$3,revision=revision+1 WHERE workspace_id=$1 AND group_id=$2", &[&workspace, &group_id, &display_name]).map_err(db)?;
                receipt.group = Some(load_group(tx, workspace, group_id)?);
            }
            ServerAuthorizationMutation::SaveTemplate {
                group_id,
                expected_revision,
                expected_template_revision,
                template,
            } => {
                editable_group(group_id)?;
                let group = load_group(tx, workspace, group_id)?;
                cas(group.revision, *expected_revision)?;
                cas(group.template_revision, *expected_template_revision)?;
                catalog.validate_snapshot_update(&group.template, template)?;
                protected_change(owner, &group.template, template)?;
                protected_file_change(owner, &group.template, template)?;
                tx.execute("UPDATE yichen_server.authorization_groups SET template_json=$3,template_revision=template_revision+1,revision=revision+1 WHERE workspace_id=$1 AND group_id=$2", &[&workspace, &group_id, &json(template)?]).map_err(db)?;
                receipt.group = Some(load_group(tx, workspace, group_id)?);
            }
            ServerAuthorizationMutation::DeleteGroup {
                group_id,
                expected_revision,
            } => {
                editable_group(group_id)?;
                let group = load_group(tx, workspace, group_id)?;
                cas(group.revision, *expected_revision)?;
                if !group_members(tx, workspace, group_id)?.is_empty() {
                    return Err(ServerAuthorizationError::GroupNotEmpty);
                }
                protected_change(
                    owner,
                    &group.template,
                    &ServerAuthorizationSnapshot::default(),
                )?;
                protected_file_change(owner, &group.template, &ServerAuthorizationSnapshot::default())?;
                tx.execute(
                    "INSERT INTO yichen_server.authorization_group_tombstones VALUES($1,$2)",
                    &[&workspace, &group_id],
                )
                .map_err(db)?;
                tx.execute("DELETE FROM yichen_server.authorization_groups WHERE workspace_id=$1 AND group_id=$2", &[&workspace, &group_id]).map_err(db)?;
            }
            ServerAuthorizationMutation::JoinMember {
                member_id,
                group_id,
                expected_template_revision,
            } => {
                hex(member_id, 32)?;
                editable_group(group_id)?;
                ensure_shared_subject(tx, workspace, member_id)?;
                if tx.query_opt("SELECT member_id FROM yichen_server.authorization_current WHERE workspace_id=$1 AND member_id=$2", &[&workspace, &member_id]).map_err(db)?.is_some() { return Err(ServerAuthorizationError::Conflict); }
                let group = load_group(tx, workspace, group_id)?;
                cas(group.template_revision, *expected_template_revision)?;
                catalog.validate_template_copy(&group.template)?;
                protected_change(
                    owner,
                    &ServerAuthorizationSnapshot::default(),
                    &group.template,
                )?;
                let member = copied(
                    member_id,
                    &group,
                    1,
                    ServerAuthorizationCopyKind::Join,
                    &request.operation_id,
                );
                insert_snapshot(tx, workspace, &member)?;
                receipt.members.push(member_revision(&member));
            }
            ServerAuthorizationMutation::TransferMember {
                member_id,
                expected_revision,
                group_id,
                expected_template_revision,
            } => {
                hex(member_id, 32)?;
                editable_group(group_id)?;
                ensure_shared_subject(tx, workspace, member_id)?;
                let before = load_member(tx, workspace, member_id)?;
                cas(before.revision, *expected_revision)?;
                let group = load_group(tx, workspace, group_id)?;
                cas(group.template_revision, *expected_template_revision)?;
                if before.group_id == *group_id {
                    receipt.changed = false;
                    receipt.members.push(member_revision(&before));
                    return Ok(receipt);
                }
                let mut member = before;
                member.group_id = group.group_id;
                member.revision = next(member.revision)?;
                insert_snapshot(tx, workspace, &member)?;
                receipt.members.push(member_revision(&member));
            }
            ServerAuthorizationMutation::EditMember {
                member_id,
                expected_revision,
                snapshot,
            } => {
                hex(member_id, 32)?;
                ensure_shared_subject(tx, workspace, member_id)?;
                let mut member = load_member(tx, workspace, member_id)?;
                cas(member.revision, *expected_revision)?;
                catalog.validate_snapshot_update(&member.snapshot, snapshot)?;
                protected_change(owner, &member.snapshot, snapshot)?;
                protected_file_change(owner, &member.snapshot, snapshot)?;
                member.revision = next(member.revision)?;
                member.snapshot = snapshot.clone();
                member.copy_origin.kind = ServerAuthorizationCopyKind::PersonalEdit;
                member.copy_origin.operation_id = request.operation_id.clone();
                insert_snapshot(tx, workspace, &member)?;
                receipt.members.push(member_revision(&member));
            }
            ServerAuthorizationMutation::CommitOverwrite { preview_id } => {
                identifier(preview_id)?;
                let row = tx.query_opt("SELECT actor_key,preview_json FROM yichen_server.authorization_previews WHERE workspace_id=$1 AND preview_id=$2", &[&workspace, &preview_id]).map_err(db)?.ok_or(ServerAuthorizationError::NotFound)?;
                if row.get::<_, String>(0) != actor_key(tx, actor)? {
                    return Err(ServerAuthorizationError::Denied);
                }
                let preview: ServerAuthorizationOverwritePreview = decode(row.get(1))?;
                let group = load_group(tx, workspace, &preview.group_id)?;
                cas(group.revision, preview.group_revision)?;
                cas(group.template_revision, preview.template_revision)?;
                if group.template != preview.template
                    || group_members(tx, workspace, &preview.group_id)? != preview.members
                {
                    return Err(ServerAuthorizationError::Conflict);
                }
                if preview.members.len() > SERVER_AUTHORIZATION_MAX_OVERWRITE_MEMBERS {
                    return Err(ServerAuthorizationError::LimitExceeded);
                }
                catalog
                    .validate_template_copy(&preview.template)
                    .map_err(|_| ServerAuthorizationError::Conflict)?;
                for expected in &preview.members {
                    ensure_shared_subject(tx, workspace, &expected.member_id)?;
                    let before = load_member(tx, workspace, &expected.member_id)?;
                    protected_change(owner, &before.snapshot, &preview.template)?;
                }
                for expected in &preview.members {
                    let member = copied(
                        &expected.member_id,
                        &group,
                        next(expected.revision)?,
                        ServerAuthorizationCopyKind::ManualOverwrite,
                        &request.operation_id,
                    );
                    insert_snapshot(tx, workspace, &member)?;
                    receipt.members.push(member_revision(&member));
                }
                receipt.changed = !preview.members.is_empty();
            }
        }
        Ok(receipt)
    }

    /// A complete explicit map is required; this report does not modify or activate anyone.
    pub fn migration_dry_run(
        &self,
        owner: &TrustedLocalOwnerContext,
        mappings: Vec<ServerAuthorizationMigrationMapping>,
        now: u64,
    ) -> Result<ServerAuthorizationMigrationPlan> {
        let mut client = self
            .client
            .lock()
            .map_err(|_| ServerAuthorizationError::Unavailable)?;
        let mut tx = client.transaction().map_err(db)?;
        resolve_actor(
            &mut tx,
            &ServerAuthorizationActor::LocalOwner(owner.clone()),
            now,
        )?;
        lock_state(&mut tx, &owner.workspace_id, false)?;
        let legacy = legacy_subjects(&mut tx, &owner.workspace_id)?;
        let catalog = current_catalog(&mut tx, &owner.workspace_id)?;
        validate_mapping(&mut tx, &owner.workspace_id, &mappings, &legacy, &catalog)?;
        let groups = migration_groups(&mut tx, &owner.workspace_id, &mappings)?;
        let forum_exposure = forum_exposure(&mut tx, &owner.workspace_id)?;
        Ok(ServerAuthorizationMigrationPlan {
            members: mappings,
            legacy_member_ids: legacy,
            groups,
            forum_exposure,
        })
    }

    /// Applies only the exact owner-confirmed dry run; legacy status, sessions and forum visibility are untouched.
    pub fn activate_migration(
        &self,
        owner: &TrustedLocalOwnerContext,
        plan: &ServerAuthorizationMigrationPlan,
        operation_id: &str,
        trace_id: &str,
        now: u64,
    ) -> Result<ServerAuthorizationWriteReceipt> {
        identifier(operation_id)?;
        identifier(trace_id)?;
        time(now)?;
        let mut client = self
            .client
            .lock()
            .map_err(|_| ServerAuthorizationError::Unavailable)?;
        let mut tx = client.transaction().map_err(db)?;
        lock_state(&mut tx, &owner.workspace_id, true)?;
        let key = resolve_actor(
            &mut tx,
            &ServerAuthorizationActor::LocalOwner(owner.clone()),
            now,
        )?;
        let fingerprint = digest(&json(&("migration", plan, trace_id))?);
        if let Some(receipt) = replay(
            &mut tx,
            &owner.workspace_id,
            operation_id,
            &key,
            &fingerprint,
        )? {
            return Ok(receipt);
        }
        let legacy = legacy_subjects(&mut tx, &owner.workspace_id)?;
        if legacy != plan.legacy_member_ids {
            return Err(ServerAuthorizationError::Conflict);
        }
        if migration_groups(&mut tx, &owner.workspace_id, &plan.members)? != plan.groups {
            return Err(ServerAuthorizationError::Conflict);
        }
        if forum_exposure(&mut tx, &owner.workspace_id)? != plan.forum_exposure {
            return Err(ServerAuthorizationError::Conflict);
        }
        let catalog = current_catalog(&mut tx, &owner.workspace_id)?;
        validate_mapping(
            &mut tx,
            &owner.workspace_id,
            &plan.members,
            &legacy,
            &catalog,
        )?;
        let mut receipt = ServerAuthorizationWriteReceipt {
            operation_id: operation_id.into(),
            changed: !plan.members.is_empty(),
            members: vec![],
            group: None,
        };
        for mapping in &plan.members {
            if tx.query_opt("SELECT member_id FROM yichen_server.authorization_current WHERE workspace_id=$1 AND member_id=$2", &[&owner.workspace_id, &mapping.member_id]).map_err(db)?.is_some() {
                let current = load_member(&mut tx, &owner.workspace_id, &mapping.member_id)?;
                if current.snapshot != mapping.snapshot || current.group_id != mapping.group_id { return Err(ServerAuthorizationError::Conflict); }
                receipt.members.push(member_revision(&current));
                continue;
            }
            let group = load_group(&mut tx, &owner.workspace_id, &mapping.group_id)?;
            let mut member = copied(
                &mapping.member_id,
                &group,
                1,
                ServerAuthorizationCopyKind::Migration,
                operation_id,
            );
            member.snapshot = mapping.snapshot.clone();
            insert_snapshot(&mut tx, &owner.workspace_id, &member)?;
            receipt.members.push(member_revision(&member));
        }
        tx.execute(
            "UPDATE yichen_server.authorization_state SET active=true WHERE workspace_id=$1",
            &[&owner.workspace_id],
        )
        .map_err(db)?;
        record_operation(
            &mut tx,
            &owner.workspace_id,
            &key,
            operation_id,
            trace_id,
            &fingerprint,
            &receipt,
            &json(plan)?,
            now,
        )?;
        tx.commit().map_err(db)?;
        Ok(receipt)
    }

    pub fn management_snapshot(
        &self,
        actor: &ServerAuthorizationActor,
        now: u64,
    ) -> Result<ServerAuthorizationManagementSnapshot> {
        let mut client = self
            .client
            .lock()
            .map_err(|_| ServerAuthorizationError::Unavailable)?;
        let mut tx = client.transaction().map_err(db)?;
        resolve_actor(&mut tx, actor, now)?;
        let initialized = tx.query_opt("SELECT active FROM yichen_server.authorization_state WHERE workspace_id=$1 FOR SHARE", &[&actor.workspace_id()]).map_err(db)?;
        let local_owner = matches!(actor, ServerAuthorizationActor::LocalOwner(_));
        let mut snapshot = ServerAuthorizationManagementSnapshot {
            schema_version: SERVER_AUTHORIZATION_SCHEMA_VERSION,
            workspace_id: actor.workspace_id().into(),
            initialized: initialized.is_some(),
            active: initialized.as_ref().is_some_and(|row| row.get(0)),
            local_owner,
            groups: vec![],
            members: vec![],
            permissions: vec![],
        };
        if !snapshot.initialized {
            if !local_owner {
                return Err(ServerAuthorizationError::Denied);
            }
            return Ok(snapshot);
        }
        let catalog = current_catalog(&mut tx, actor.workspace_id())?;
        require_manager(&mut tx, actor, &catalog, now)?;
        for row in tx.query("SELECT group_id FROM yichen_server.authorization_groups WHERE workspace_id=$1 ORDER BY group_id", &[&actor.workspace_id()]).map_err(db)? {
            snapshot.groups.push(load_group(&mut tx, actor.workspace_id(), row.get(0))?);
        }
        for row in tx.query("SELECT member_id, display_name, status FROM yichen_server.members WHERE workspace_id=$1 AND role<>'owner' ORDER BY member_id", &[&actor.workspace_id()]).map_err(db)? {
            let member_id: String = row.get(0);
            let authorization = match load_member(&mut tx, actor.workspace_id(), &member_id) {
                Ok(member) => Some(member), Err(ServerAuthorizationError::NotFound) => None, Err(error) => return Err(error),
            };
            let status: String = row.get(2);
            let devices = tx.query("SELECT device_id,device_name,status FROM yichen_server.member_devices WHERE workspace_id=$1 AND member_id=$2 ORDER BY device_id", &[&actor.workspace_id(), &member_id]).map_err(db)?.into_iter().map(|device| ServerMemberDeviceSummary { device_id: device.get(0), device_name: device.get(1), status: device.get(2), last_interaction_at_unix_ms: None }).collect();
            snapshot.members.push(ServerAuthorizationManagedMember { member_id, display_name: row.get(1), status: match status.as_str() {
                "active" => ServerMemberStatus::Active, "suspended" => ServerMemberStatus::Suspended,
                "removed" => ServerMemberStatus::Removed, _ => return Err(ServerAuthorizationError::CorruptRecord),
            }, authorization, devices });
        }
        snapshot.permissions = catalog
            .definitions()
            .into_iter()
            .map(|definition| ServerAuthorizationPermissionEntry {
                permission_id: definition.permission_id,
                display_name: definition.display_name,
                definition_version: definition.definition_version,
                security_epoch: definition.security_epoch,
                available: definition.published && definition.adapter_available,
            })
            .collect();
        Ok(snapshot)
    }

    pub fn set_member_status(
        &self,
        actor: &ServerAuthorizationActor,
        member_id: &str,
        expected_revision: u64,
        expected_status: ServerMemberStatus,
        status: ServerMemberStatus,
        operation_id: &str,
        trace_id: &str,
        now: u64,
    ) -> Result<ServerAuthorizationWriteReceipt> {
        identifier(member_id)?;
        identifier(operation_id)?;
        identifier(trace_id)?;
        time(now)?;
        let mut client = self
            .client
            .lock()
            .map_err(|_| ServerAuthorizationError::Unavailable)?;
        let mut tx = client.transaction().map_err(db)?;
        lock_state(&mut tx, actor.workspace_id(), true)?;
        let key = resolve_actor(&mut tx, actor, now)?;
        let fingerprint = digest(&json(&(
            "member_status",
            member_id,
            expected_revision,
            expected_status,
            status,
            trace_id,
        ))?);
        if let Some(receipt) = replay(
            &mut tx,
            actor.workspace_id(),
            operation_id,
            &key,
            &fingerprint,
        )? {
            return Ok(receipt);
        }
        self.assert_account_lifecycle_allowed(&mut tx, actor, member_id, now)?;
        let member = load_member(&mut tx, actor.workspace_id(), member_id)?;
        cas(member.revision, expected_revision)?;
        let as_str = |value| match value {
            ServerMemberStatus::Active => "active",
            ServerMemberStatus::Suspended => "suspended",
            ServerMemberStatus::Removed => "removed",
        };
        let row = tx.query_one("SELECT status FROM yichen_server.members WHERE workspace_id=$1 AND member_id=$2 FOR UPDATE", &[&actor.workspace_id(), &member_id]).map_err(db)?;
        if row.get::<_, String>(0) != as_str(expected_status) {
            return Err(ServerAuthorizationError::Conflict);
        }
        let changed = status != expected_status;
        if changed {
            tx.execute(
                "UPDATE yichen_server.members SET status=$3 WHERE workspace_id=$1 AND member_id=$2",
                &[&actor.workspace_id(), &member_id, &as_str(status)],
            )
            .map_err(db)?;
            if status != ServerMemberStatus::Active {
                tx.execute("UPDATE yichen_server.short_sessions SET state='revoked' WHERE workspace_id=$1 AND member_id=$2 AND state='active'", &[&actor.workspace_id(), &member_id]).map_err(db)?;
            }
        }
        let receipt = ServerAuthorizationWriteReceipt {
            operation_id: operation_id.into(),
            changed,
            members: vec![member_revision(&member)],
            group: None,
        };
        record_operation(
            &mut tx,
            actor.workspace_id(),
            &key,
            operation_id,
            trace_id,
            &fingerprint,
            &receipt,
            &json(&(expected_status, status))?,
            now,
        )?;
        tx.commit().map_err(db)?;
        Ok(receipt)
    }

    /// Non-owner lifecycle consumers must call this in the same transaction as their change.
    pub fn revoke_member_device(
        &self,
        actor: &ServerAuthorizationActor,
        member_id: &str,
        device_id: &str,
        expected_revision: u64,
        operation_id: &str,
        trace_id: &str,
        now: u64,
    ) -> Result<ServerAuthorizationWriteReceipt> {
        identifier(member_id)?;
        identifier(device_id)?;
        identifier(operation_id)?;
        identifier(trace_id)?;
        time(now)?;
        let mut client = self
            .client
            .lock()
            .map_err(|_| ServerAuthorizationError::Unavailable)?;
        let mut tx = client.transaction().map_err(db)?;
        lock_state(&mut tx, actor.workspace_id(), true)?;
        let key = resolve_actor(&mut tx, actor, now)?;
        let fingerprint = digest(&json(&(
            "revoke_device",
            member_id,
            device_id,
            expected_revision,
            trace_id,
        ))?);
        if let Some(receipt) = replay(
            &mut tx,
            actor.workspace_id(),
            operation_id,
            &key,
            &fingerprint,
        )? {
            return Ok(receipt);
        }
        self.assert_account_lifecycle_allowed(&mut tx, actor, member_id, now)?;
        let member = load_member(&mut tx, actor.workspace_id(), member_id)?;
        cas(member.revision, expected_revision)?;
        let row = tx.query_opt("SELECT status FROM yichen_server.member_devices WHERE workspace_id=$1 AND member_id=$2 AND device_id=$3 FOR UPDATE", &[&actor.workspace_id(), &member_id, &device_id]).map_err(db)?.ok_or(ServerAuthorizationError::NotFound)?;
        let changed = row.get::<_, String>(0) != "revoked";
        if changed {
            tx.execute("UPDATE yichen_server.member_devices SET status='revoked',revoked_at_unix_ms=$4 WHERE workspace_id=$1 AND member_id=$2 AND device_id=$3", &[&actor.workspace_id(), &member_id, &device_id, &time(now)?]).map_err(db)?;
            tx.execute("UPDATE yichen_server.short_sessions SET state='revoked' WHERE workspace_id=$1 AND member_id=$2 AND device_id=$3 AND state='active'", &[&actor.workspace_id(), &member_id, &device_id]).map_err(db)?;
            tx.execute("UPDATE yichen_server.account_grants SET revoked=true WHERE account_id IN (SELECT account_id FROM yichen_server.accounts WHERE workspace_id=$1 AND member_id=$2) AND device_id=$3", &[&actor.workspace_id(), &member_id, &device_id]).map_err(db)?;
        }
        let receipt = ServerAuthorizationWriteReceipt {
            operation_id: operation_id.into(),
            changed,
            members: vec![member_revision(&member)],
            group: None,
        };
        record_operation(
            &mut tx,
            actor.workspace_id(),
            &key,
            operation_id,
            trace_id,
            &fingerprint,
            &receipt,
            &json(&(member_id, device_id))?,
            now,
        )?;
        tx.commit().map_err(db)?;
        Ok(receipt)
    }

    /// Non-owner lifecycle consumers must call this in the same transaction as their change.
    pub fn assert_account_lifecycle_allowed(
        &self,
        tx: &mut Transaction<'_>,
        actor: &ServerAuthorizationActor,
        target_member: &str,
        now: u64,
    ) -> Result<()> {
        lock_state(tx, actor.workspace_id(), false)?;
        let catalog = current_catalog(tx, actor.workspace_id())?;
        require_manager(tx, actor, &catalog, now)?;
        ensure_shared_subject(tx, actor.workspace_id(), target_member)?;
        let target = load_member(tx, actor.workspace_id(), target_member)?;
        if !matches!(actor, ServerAuthorizationActor::LocalOwner(_))
            && target.snapshot.has_authorization_modify()
        {
            return Err(ServerAuthorizationError::Denied);
        }
        Ok(())
    }

    /// Caller owns an open transaction; retain its locks through the domain effect/commit.
    /// For non-DB effects retain the transaction until the actual short effect finishes;
    /// an uncertain effect must be recovered from its own durable receipt, never retried blindly.
    pub fn final_effect_fence(
        &self,
        tx: &mut Transaction<'_>,
        member: &SharedMemberContext,
        expected_revision: u64,
        permission_id: &str,
        now: u64,
    ) -> Result<ServerMemberAuthorization> {
        lock_state(tx, &member.workspace_id, false)?;
        require_active(tx, &member.workspace_id)?;
        let actor = ServerAuthorizationActor::SharedMember(member.clone());
        let key = resolve_actor(tx, &actor, now)?;
        let id = key
            .strip_prefix("member:")
            .ok_or(ServerAuthorizationError::Denied)?;
        let authorization = load_member(tx, &member.workspace_id, id)?;
        cas(authorization.revision, expected_revision)?;
        if !current_catalog(tx, &member.workspace_id)?
            .permits(&authorization.snapshot, permission_id)
        {
            return Err(ServerAuthorizationError::Denied);
        }
        Ok(authorization)
    }

    /// Hold the state/session fence across a short external effect. None is the explicit legacy mode.
    pub fn with_shared_effect_if_active<T, E>(
        &self,
        context: &SharedMemberContext,
        permission: Option<&str>,
        now: u64,
        effect: impl FnOnce() -> std::result::Result<T, E>,
    ) -> std::result::Result<T, ServerAuthorizedEffectError<E>> {
        self.with_shared_effect_checked(context, permission, None, now, effect)
    }

    /// Current authenticated member/device/key are held across a short domain
    /// callback. None retains only the existing baseline permission semantics.
    pub fn with_shared_device_effect_if_active<T, E>(
        &self,
        context: &SharedMemberContext,
        permission: Option<&str>,
        expected_member: &str,
        expected_device: &str,
        expected_device_public_key: &str,
        now: u64,
        effect: impl FnOnce() -> std::result::Result<T, E>,
    ) -> std::result::Result<T, ServerAuthorizedEffectError<E>> {
        hex(expected_device_public_key, 64).map_err(ServerAuthorizedEffectError::Authorization)?;
        self.with_shared_effect_checked(context, permission,
            Some((expected_member, expected_device, expected_device_public_key)), now, effect)
    }

    fn with_shared_effect_checked<T, E>(
        &self,
        context: &SharedMemberContext,
        permission: Option<&str>,
        device: Option<(&str, &str, &str)>,
        now: u64,
        effect: impl FnOnce() -> std::result::Result<T, E>,
    ) -> std::result::Result<T, ServerAuthorizedEffectError<E>> {
        let mut client = self.client.lock().map_err(|_| {
            ServerAuthorizedEffectError::Authorization(ServerAuthorizationError::Unavailable)
        })?;
        let mut tx = client
            .transaction()
            .map_err(|error| ServerAuthorizedEffectError::Authorization(db(error)))?;
        let requirement = permission
            .map(SharedAuthorizationRequirement::Permission)
            .unwrap_or(SharedAuthorizationRequirement::Baseline(
                ServerSharedBaseline::MemberConversation,
            ));
        shared_authorization_if_active(
            &mut tx,
            &context.workspace_id,
            &context.session_id,
            requirement,
            now,
        )
        .map_err(ServerAuthorizedEffectError::Authorization)?;
        if let Some((expected_member, expected_device, expected_key)) = device {
            let key = resolve_actor(&mut tx, &ServerAuthorizationActor::SharedMember(context.clone()), now)
                .map_err(ServerAuthorizedEffectError::Authorization)?;
            require_file_session_identity(&mut tx, context, &key, expected_member, expected_device)
                .map_err(ServerAuthorizedEffectError::Authorization)?;
            require_session_device_key(&mut tx, context, expected_member, expected_device, expected_key)
                .map_err(ServerAuthorizedEffectError::Authorization)?;
        }
        let result = effect().map_err(ServerAuthorizedEffectError::Effect)?;
        tx.commit()
            .map_err(|_| ServerAuthorizedEffectError::EffectUncertain)?;
        Ok(result)
    }

    /// Request-local file policy, qualified once against the actual current
    /// session. No transaction or database lock escapes this method.
    pub fn file_authorization_snapshot(
        &self,
        context: &SharedMemberContext,
        expected_member: &str,
        expected_device: &str,
        now: u64,
    ) -> Result<(ServerMemberAuthorization, ServerAuthorizationCatalog)> {
        let mut client = self.client.lock().map_err(|_| ServerAuthorizationError::Unavailable)?;
        let mut tx = client.transaction().map_err(db)?;
        lock_state(&mut tx, &context.workspace_id, false)?;
        require_active(&mut tx, &context.workspace_id)?;
        let key = resolve_actor(&mut tx, &ServerAuthorizationActor::SharedMember(context.clone()), now)?;
        require_file_session_identity(&mut tx, context, &key, expected_member, expected_device)?;
        let authorization = load_member(&mut tx, &context.workspace_id, expected_member)?;
        let catalog = current_catalog(&mut tx, &context.workspace_id)?;
        tx.commit().map_err(db)?;
        Ok((authorization, catalog))
    }

    /// Invoke only after the domain's durable effect turn has been obtained.
    /// A1 owns this transaction; the callback owns its separate domain commit.
    pub fn with_file_effect<T, E>(
        &self,
        context: &SharedMemberContext,
        expected_member: &str,
        expected_device: &str,
        checks: &[(ServerFileAuthorizationTarget, ServerFileAction, u64)],
        now: u64,
        effect: impl FnOnce() -> std::result::Result<T, E>,
    ) -> std::result::Result<T, ServerAuthorizedEffectError<E>> {
        self.with_file_checks(context, expected_member, expected_device, checks, None, now, effect)
    }

    /// One current member/catalog under the original S fence. Invoke only in
    /// the admitted directory Delete turn; the callback proves the registered
    /// descendant scope without entering A1 again.
    pub fn with_directory_delete_effect<T, E>(
        &self,
        context: &SharedMemberContext,
        expected_member: &str,
        expected_device: &str,
        source: &ServerFileAuthorizationTarget,
        expected_revision: u64,
        now: u64,
        effect: impl FnOnce(&ServerMemberAuthorization, &ServerAuthorizationCatalog)
            -> std::result::Result<T, E>,
    ) -> std::result::Result<T, ServerAuthorizedEffectError<E>> {
        directory_delete_effect::with_effect(self, context, expected_member, expected_device,
            source, expected_revision, now, effect)
    }

    /// The original Move turn holds one current member/catalog S lease. The
    /// domain proves all registered descendants using only this policy view.
    pub fn with_directory_move_effect<T, E>(
        &self,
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
        directory_move_effect::with_effect(self, context, expected_member, expected_device,
            source, parent, expected_revision, now, effect)
    }

    /// Short current-source Download fence around a local canonical-task CAS.
    /// It is not a file-effect turn or receipt. The callback cannot enter a file
    /// queue, call authorization again, or wait for a remote peer.
    pub fn with_file_download_acceptance<T, E>(
        &self,
        context: &SharedMemberContext,
        expected_member: &str,
        expected_device: &str,
        target: &ServerFileAuthorizationTarget,
        expected_revision: u64,
        expected_device_public_key: &str,
        now: u64,
        accept: impl FnOnce() -> std::result::Result<T, E>,
    ) -> std::result::Result<T, ServerAuthorizedEffectError<E>> {
        hex(expected_device_public_key, 64).map_err(ServerAuthorizedEffectError::Authorization)?;
        self.with_file_checks(context, expected_member, expected_device,
            &[(target.clone(), ServerFileAction::Download, expected_revision)],
            Some(expected_device_public_key), now, accept)
    }

    fn with_file_checks<T, E>(
        &self,
        context: &SharedMemberContext,
        expected_member: &str,
        expected_device: &str,
        checks: &[(ServerFileAuthorizationTarget, ServerFileAction, u64)],
        expected_device_public_key: Option<&str>,
        now: u64,
        effect: impl FnOnce() -> std::result::Result<T, E>,
    ) -> std::result::Result<T, ServerAuthorizedEffectError<E>> {
        if checks.is_empty() || checks.len() > 16 {
            return Err(ServerAuthorizedEffectError::Authorization(ServerAuthorizationError::InvalidInput));
        }
        let mut client = self.client.lock().map_err(|_| {
            ServerAuthorizedEffectError::Authorization(ServerAuthorizationError::Unavailable)
        })?;
        let mut tx = client.transaction().map_err(|error| ServerAuthorizedEffectError::Authorization(db(error)))?;
        for (target, action, revision) in checks {
            let authorization = self.file_effect_fence(&mut tx, context, *revision, target, *action, now)
                .map_err(ServerAuthorizedEffectError::Authorization)?;
            require_file_session_identity(&mut tx, context, &format!("member:{}", authorization.member_id),
                expected_member, expected_device).map_err(ServerAuthorizedEffectError::Authorization)?;
        }
        if let Some(expected_key) = expected_device_public_key {
            require_session_device_key(&mut tx, context, expected_member, expected_device, expected_key)
                .map_err(ServerAuthorizedEffectError::Authorization)?;
        }
        let result = effect().map_err(ServerAuthorizedEffectError::Effect)?;
        tx.commit().map_err(|_| ServerAuthorizedEffectError::EffectUncertain)?;
        Ok(result)
    }

    /// Keep the native owner's source fence through the actual root effect and
    /// its trusted projection/audit. None is an owner-only non-catalog effect.
    pub fn with_published_roots_effect<T, E>(
        &self,
        owner: &TrustedLocalOwnerContext,
        now: u64,
        effect: impl FnOnce() -> std::result::Result<(T, Option<ServerPublishedRootsUpdate>), E>,
    ) -> std::result::Result<T, ServerAuthorizedEffectError<E>> {
        self.with_directory_reconciliation_effect(owner, &ServerAuthorizationActor::LocalOwner(owner.clone()),
            None, now, effect)
    }

    /// The file owner supplies only confirmed native binding invalidations.
    /// A member may trigger that proof check, not edit ACLs. Both the current
    /// native owner and the triggering session/device are held in this one X
    /// transaction; the callback must not call A1, native IO or FIFO again.
    pub fn with_directory_reconciliation_effect<T, E>(
        &self,
        owner: &TrustedLocalOwnerContext,
        actor: &ServerAuthorizationActor,
        expected_member_device: Option<(&str, &str)>,
        now: u64,
        effect: impl FnOnce() -> std::result::Result<(T, Option<ServerPublishedRootsUpdate>), E>,
    ) -> std::result::Result<T, ServerAuthorizedEffectError<E>> {
        if actor.workspace_id() != owner.workspace_id {
            return Err(ServerAuthorizedEffectError::Authorization(ServerAuthorizationError::Denied));
        }
        let mut client = self.client.lock().map_err(|_| {
            ServerAuthorizedEffectError::Authorization(ServerAuthorizationError::Unavailable)
        })?;
        let mut tx = client.transaction().map_err(|error| ServerAuthorizedEffectError::Authorization(db(error)))?;
        self.published_roots_change_fence(&mut tx, owner, now).map_err(ServerAuthorizedEffectError::Authorization)?;
        let key = resolve_actor(&mut tx, actor, now).map_err(ServerAuthorizedEffectError::Authorization)?;
        match (actor, expected_member_device) {
            (ServerAuthorizationActor::SharedMember(context), Some((member, device))) => {
                require_file_session_identity(&mut tx, context, &key, member, device)
                    .map_err(ServerAuthorizedEffectError::Authorization)?;
            }
            (ServerAuthorizationActor::LocalOwner(current), None)
                if current.person_id == owner.person_id && current.device_id == owner.device_id => {}
            _ => return Err(ServerAuthorizedEffectError::Authorization(ServerAuthorizationError::Denied)),
        }
        let (result, roots) = effect().map_err(ServerAuthorizedEffectError::Effect)?;
        if let Some(update) = roots {
            let roots = match update {
                ServerPublishedRootsUpdate::Complete(roots) => roots,
                ServerPublishedRootsUpdate::Partial(mut roots) => {
                    let current = current_catalog(&mut tx, &owner.workspace_id)
                        .map_err(|_| ServerAuthorizedEffectError::EffectUncertain)?;
                    retain_partial_anchors(&mut roots, &current);
                    roots
                }
            };
            self.reconcile_published_roots_in_transaction(&mut tx, owner, roots, now)
                .map_err(|_| ServerAuthorizedEffectError::EffectUncertain)?;
        }
        tx.commit().map_err(|_| ServerAuthorizedEffectError::EffectUncertain)?;
        Ok(result)
    }

    /// Native-owner file-editor metadata only. The callback cannot enter the file
    /// FIFO, native IO, an A1 method or a mapping write. No legacy fallback.
    pub fn with_file_directory_catalog<T, E>(
        &self,
        actor: &ServerAuthorizationActor,
        expected_member_device: Option<(&str, &str)>,
        now: u64,
        read: impl FnOnce(&[ServerFileRootDefinition]) -> std::result::Result<T, E>,
    ) -> std::result::Result<T, ServerAuthorizedEffectError<E>> {
        if !matches!(actor, ServerAuthorizationActor::LocalOwner(_)) {
            return Err(ServerAuthorizedEffectError::Authorization(ServerAuthorizationError::Denied));
        }
        self.with_directory_catalog_fence(actor, expected_member_device, now, read)
    }

    /// Native-owner original-receipt bookkeeping only. The callback may CAS an
    /// existing pending ACK, not publish, enter the FIFO or perform native IO.
    pub fn with_file_directory_publication_ack<T, E>(
        &self,
        owner: &TrustedLocalOwnerContext,
        now: u64,
        ack: impl FnOnce(&[ServerFileRootDefinition]) -> std::result::Result<T, E>,
    ) -> std::result::Result<T, ServerAuthorizedEffectError<E>> {
        self.with_directory_catalog_fence(&ServerAuthorizationActor::LocalOwner(owner.clone()), None, now, ack)
    }

    fn with_directory_catalog_fence<T, E>(
        &self,
        actor: &ServerAuthorizationActor,
        expected_member_device: Option<(&str, &str)>,
        now: u64,
        read: impl FnOnce(&[ServerFileRootDefinition]) -> std::result::Result<T, E>,
    ) -> std::result::Result<T, ServerAuthorizedEffectError<E>> {
        let mut client = self.client.lock().map_err(|_| {
            ServerAuthorizedEffectError::Authorization(ServerAuthorizationError::Unavailable)
        })?;
        let mut tx = client.transaction()
            .map_err(|error| ServerAuthorizedEffectError::Authorization(db(error)))?;
        lock_state(&mut tx, actor.workspace_id(), false)
            .map_err(ServerAuthorizedEffectError::Authorization)?;
        require_active(&mut tx, actor.workspace_id())
            .map_err(ServerAuthorizedEffectError::Authorization)?;
        let key = resolve_actor(&mut tx, actor, now)
            .map_err(ServerAuthorizedEffectError::Authorization)?;
        match (actor, expected_member_device) {
            (ServerAuthorizationActor::SharedMember(context), Some((member, device))) => {
                require_file_session_identity(&mut tx, context, &key, member, device)
                    .map_err(ServerAuthorizedEffectError::Authorization)?;
            }
            (ServerAuthorizationActor::LocalOwner(_), None) => {}
            _ => return Err(ServerAuthorizedEffectError::Authorization(ServerAuthorizationError::Denied)),
        }
        let catalog = current_catalog(&mut tx, actor.workspace_id())
            .map_err(ServerAuthorizedEffectError::Authorization)?;
        require_manager(&mut tx, actor, &catalog, now)
            .map_err(ServerAuthorizedEffectError::Authorization)?;
        let roots: Vec<_> = catalog.roots.values().filter(|root| root.published).cloned().collect();
        let result = read(&roots).map_err(ServerAuthorizedEffectError::Effect)?;
        tx.commit().map_err(|_| ServerAuthorizedEffectError::EffectUncertain)?;
        Ok(result)
    }

    pub fn baseline_fence(
        &self,
        tx: &mut Transaction<'_>,
        member: &SharedMemberContext,
        expected_revision: u64,
        _baseline: ServerSharedBaseline,
        now: u64,
    ) -> Result<ServerMemberAuthorization> {
        lock_state(tx, &member.workspace_id, false)?;
        require_active(tx, &member.workspace_id)?;
        let key = resolve_actor(
            tx,
            &ServerAuthorizationActor::SharedMember(member.clone()),
            now,
        )?;
        let authorization = load_member(
            tx,
            &member.workspace_id,
            key.strip_prefix("member:")
                .ok_or(ServerAuthorizationError::Denied)?,
        )?;
        cas(authorization.revision, expected_revision)?;
        Ok(authorization)
    }

    pub fn file_effect_fence(
        &self,
        tx: &mut Transaction<'_>,
        member: &SharedMemberContext,
        expected_revision: u64,
        target: &ServerFileAuthorizationTarget,
        action: ServerFileAction,
        now: u64,
    ) -> Result<ServerMemberAuthorization> {
        let authorization = self.baseline_fence(
            tx,
            member,
            expected_revision,
            ServerSharedBaseline::SharedQueueView,
            now,
        )?;
        if !current_catalog(tx, &member.workspace_id)?.permits_file(
            &authorization.snapshot,
            target,
            action,
        ) {
            return Err(ServerAuthorizationError::Denied);
        }
        Ok(authorization)
    }

    /// Acquire only after the local-file catalog item reaches its effect turn.
    /// Keep this independent A1 transaction alive through the domain callback.
    pub fn published_roots_change_fence(
        &self,
        tx: &mut Transaction<'_>,
        owner: &TrustedLocalOwnerContext,
        now: u64,
    ) -> Result<()> {
        lock_state(tx, &owner.workspace_id, true)?;
        resolve_actor(tx, &ServerAuthorizationActor::LocalOwner(owner.clone()), now)?;
        Ok(())
    }
}

fn require_file_session_identity<C: GenericClient>(
    tx: &mut C,
    context: &SharedMemberContext,
    actor_key: &str,
    expected_member: &str,
    expected_device: &str,
) -> Result<()> {
    if actor_key != format!("member:{expected_member}") {
        return Err(ServerAuthorizationError::Denied);
    }
    let device: String = tx.query_opt(
        "SELECT device_id FROM yichen_server.short_sessions WHERE workspace_id=$1 AND session_id=$2",
        &[&context.workspace_id, &context.session_id]).map_err(db)?
        .ok_or(ServerAuthorizationError::Denied)?.get(0);
    if device != expected_device { return Err(ServerAuthorizationError::Denied); }
    Ok(())
}

fn require_session_device_key<C: GenericClient>(
    tx: &mut C,
    context: &SharedMemberContext,
    expected_member: &str,
    expected_device: &str,
    expected_key: &str,
) -> Result<()> {
    // resolve_actor retains the same active device's FOR SHARE lock. Metadata
    // replacement cannot slip between this comparison and the short callback.
    let current_key: String = tx.query_opt(
        "SELECT device_public_key FROM yichen_server.member_devices WHERE workspace_id=$1 AND member_id=$2 AND device_id=$3 FOR SHARE",
        &[&context.workspace_id, &expected_member, &expected_device],
    ).map_err(db)?.ok_or(ServerAuthorizationError::Denied)?.get(0);
    if current_key != expected_key {
        return Err(ServerAuthorizationError::Denied);
    }
    Ok(())
}

fn lock_state<C: GenericClient>(tx: &mut C, workspace: &str, exclusive: bool) -> Result<()> {
    let query = if exclusive {
        "SELECT workspace_id FROM yichen_server.authorization_state WHERE workspace_id=$1 FOR UPDATE"
    } else {
        "SELECT workspace_id FROM yichen_server.authorization_state WHERE workspace_id=$1 FOR SHARE"
    };
    tx.query_opt(query, &[&workspace])
        .map_err(db)?
        .ok_or(ServerAuthorizationError::NotInitialized)?;
    Ok(())
}

pub(crate) fn authorization_active<C: GenericClient>(tx: &mut C, workspace: &str) -> Result<bool> {
    let available: bool = tx
        .query_one(
            "SELECT to_regclass('yichen_server.authorization_state') IS NOT NULL",
            &[],
        )
        .map_err(db)?
        .get(0);
    if !available {
        return Ok(false);
    }
    Ok(tx
        .query_opt(
            "SELECT active FROM yichen_server.authorization_state WHERE workspace_id=$1 FOR SHARE",
            &[&workspace],
        )
        .map_err(db)?
        .is_some_and(|row| row.get(0)))
}

pub(crate) fn membership_authorization_scope(
    tx: &mut Transaction<'_>,
    workspace: &str,
) -> Result<bool> {
    let available: bool = tx
        .query_one(
            "SELECT to_regclass('yichen_server.authorization_state') IS NOT NULL",
            &[],
        )
        .map_err(db)?
        .get(0);
    if !available {
        return Ok(false);
    }
    Ok(tx
        .query_opt(
            "SELECT active FROM yichen_server.authorization_state WHERE workspace_id=$1 FOR UPDATE",
            &[&workspace],
        )
        .map_err(db)?
        .is_some_and(|row| row.get(0)))
}

/// Approval has already been authenticated as native owner; caller holds state before domain rows.
pub(crate) fn join_approved_member(
    tx: &mut Transaction<'_>,
    workspace: &str,
    member_id: &str,
    group_id: &str,
    operation_id: &str,
    now: u64,
) -> Result<()> {
    ensure_shared_subject(tx, workspace, member_id)?;
    editable_group(group_id)?;
    let group = load_group(tx, workspace, group_id)?;
    current_catalog(tx, workspace)?.validate_template_copy(&group.template)?;
    let member = copied(
        member_id,
        &group,
        1,
        ServerAuthorizationCopyKind::Join,
        operation_id,
    );
    insert_snapshot(tx, workspace, &member)?;
    let receipt = ServerAuthorizationWriteReceipt {
        operation_id: operation_id.into(),
        changed: true,
        members: vec![member_revision(&member)],
        group: None,
    };
    record_operation(
        tx,
        workspace,
        "local:approval",
        operation_id,
        "membership.approval",
        &digest(&json(&(member_id, group_id, group.template_revision))?),
        &receipt,
        &json(&member)?,
        now,
    )
}

pub(crate) fn protect_member_identity(
    tx: &mut Transaction<'_>,
    workspace: &str,
    member: &str,
) -> Result<()> {
    if membership_authorization_scope(tx, workspace)?
        && load_member(tx, workspace, member)?
            .snapshot
            .has_authorization_modify()
    {
        return Err(ServerAuthorizationError::Denied);
    }
    Ok(())
}

fn require_active<C: GenericClient>(tx: &mut C, workspace: &str) -> Result<()> {
    if authorization_active(tx, workspace)? {
        Ok(())
    } else {
        Err(ServerAuthorizationError::NotInitialized)
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum SharedAuthorizationRequirement<'a> {
    Baseline(ServerSharedBaseline),
    Permission(&'a str),
}

/// The None branch is explicitly legacy/unactivated, never a fallback after activation.
pub(crate) fn shared_authorization_if_active(
    tx: &mut Transaction<'_>,
    workspace: &str,
    session: &str,
    requirement: SharedAuthorizationRequirement<'_>,
    now: u64,
) -> Result<Option<ServerMemberAuthorization>> {
    if !authorization_active(tx, workspace)? {
        return Ok(None);
    }
    lock_state(tx, workspace, false)?;
    let context =
        SharedMemberContext::from_authenticated_session(workspace.into(), session.into())?;
    let key = resolve_actor(tx, &ServerAuthorizationActor::SharedMember(context), now)?;
    let member = load_member(
        tx,
        workspace,
        key.strip_prefix("member:")
            .ok_or(ServerAuthorizationError::Denied)?,
    )?;
    match requirement {
        SharedAuthorizationRequirement::Baseline(_baseline) => {}
        SharedAuthorizationRequirement::Permission(permission) => {
            if !current_catalog(tx, workspace)?.permits(&member.snapshot, permission) {
                return Err(ServerAuthorizationError::Denied);
            }
        }
    }
    Ok(Some(member))
}

pub(crate) fn current_catalog<C: GenericClient>(
    tx: &mut C,
    workspace: &str,
) -> Result<ServerAuthorizationCatalog> {
    let row = tx
        .query_opt(
            "SELECT catalog_json FROM yichen_server.authorization_state WHERE workspace_id=$1",
            &[&workspace],
        )
        .map_err(db)?
        .ok_or(ServerAuthorizationError::NotInitialized)?;
    let catalog: ServerAuthorizationCatalog = decode(row.get(0))?;
    let normalized = ServerAuthorizationCatalog::new(
        catalog.permissions.values().cloned().collect(),
        catalog.roots.values().cloned().collect(),
    )
    .map_err(|_| ServerAuthorizationError::CorruptRecord)?;
    if normalized.permissions != catalog.permissions || normalized.roots != catalog.roots {
        return Err(ServerAuthorizationError::CorruptRecord);
    }
    Ok(catalog)
}

fn resolve_actor<C: GenericClient>(
    tx: &mut C,
    actor: &ServerAuthorizationActor,
    now: u64,
) -> Result<String> {
    time(now)?;
    match actor {
        ServerAuthorizationActor::LocalOwner(owner) => {
            let row = tx.query_opt("SELECT person_id,device_id FROM yichen_server.owners WHERE workspace_id=$1 FOR SHARE", &[&owner.workspace_id]).map_err(db)?.ok_or(ServerAuthorizationError::Denied)?;
            if row.get::<_, String>(0) != owner.person_id
                || row.get::<_, String>(1) != owner.device_id
            {
                return Err(ServerAuthorizationError::Denied);
            }
            Ok(format!("owner:{}:{}", owner.person_id, owner.device_id))
        }
        ServerAuthorizationActor::SharedMember(member) => {
            let row = tx.query_opt("SELECT s.member_id,s.person_id,s.device_id,s.account_authorization_json FROM yichen_server.short_sessions s JOIN yichen_server.members m ON m.workspace_id=s.workspace_id AND m.member_id=s.member_id JOIN yichen_server.member_devices d ON d.workspace_id=s.workspace_id AND d.member_id=s.member_id AND d.device_id=s.device_id WHERE s.workspace_id=$1 AND s.session_id=$2 AND s.state='active' AND s.idle_expires_at_unix_ms>$3 AND s.expires_at_unix_ms>$3 AND m.status='active' AND m.role<>'owner' AND d.status='allowed' AND d.actor_person_id=s.person_id FOR SHARE OF s,m,d", &[&member.workspace_id, &member.session_id, &time(now)?]).map_err(db)?.ok_or(ServerAuthorizationError::Denied)?;
            let id: String = row.get(0);
            let person: String = row.get(1);
            let device: String = row.get(2);
            let account: Option<ServerAccountAuthorization> =
                row.get::<_, Option<String>>(3).map(decode).transpose()?;
            if !crate::account::authorization_current(
                tx,
                &member.workspace_id,
                &id,
                &person,
                &device,
                account.as_ref(),
                now,
            )
            .map_err(db)?
            {
                return Err(ServerAuthorizationError::Denied);
            }
            ensure_shared_subject(tx, &member.workspace_id, &id)?;
            Ok(format!("member:{id}"))
        }
    }
}

fn actor_key<C: GenericClient>(tx: &mut C, actor: &ServerAuthorizationActor) -> Result<String> {
    match actor {
        ServerAuthorizationActor::LocalOwner(owner) => Ok(format!("owner:{}:{}", owner.person_id, owner.device_id)),
        ServerAuthorizationActor::SharedMember(member) => tx.query_opt("SELECT member_id FROM yichen_server.short_sessions WHERE workspace_id=$1 AND session_id=$2", &[&member.workspace_id, &member.session_id]).map_err(db)?.map(|r| format!("member:{}", r.get::<_, String>(0))).ok_or(ServerAuthorizationError::Denied),
    }
}
fn require_manager<C: GenericClient>(
    tx: &mut C,
    actor: &ServerAuthorizationActor,
    catalog: &ServerAuthorizationCatalog,
    now: u64,
) -> Result<String> {
    let key = resolve_actor(tx, actor, now)?;
    if let Some(member) = key.strip_prefix("member:") {
        require_active(tx, actor.workspace_id())?;
        let authorization = load_member(tx, actor.workspace_id(), member)?;
        if !catalog.permits(&authorization.snapshot, SERVER_AUTHORIZATION_MODIFY) {
            return Err(ServerAuthorizationError::Denied);
        }
    }
    Ok(key)
}
fn ensure_shared_subject<C: GenericClient>(
    tx: &mut C,
    workspace: &str,
    member: &str,
) -> Result<()> {
    hex(member, 32)?;
    let row = tx.query_opt("SELECT m.role,EXISTS(SELECT 1 FROM yichen_server.owners o WHERE o.workspace_id=m.workspace_id AND o.person_id=m.person_id AND NOT m.account_managed) FROM yichen_server.members m WHERE workspace_id=$1 AND member_id=$2 FOR SHARE", &[&workspace, &member]).map_err(db)?.ok_or(ServerAuthorizationError::NotFound)?;
    if row.get::<_, String>(0) == "owner" || row.get::<_, bool>(1) {
        return Err(ServerAuthorizationError::Denied);
    }
    Ok(())
}
fn load_group<C: GenericClient>(
    tx: &mut C,
    workspace: &str,
    group: &str,
) -> Result<ServerAuthorizationGroup> {
    let row = tx.query_opt("SELECT group_id,display_name,revision,template_revision,template_json FROM yichen_server.authorization_groups WHERE workspace_id=$1 AND group_id=$2", &[&workspace, &group]).map_err(db)?.ok_or(ServerAuthorizationError::NotFound)?;
    group_row(&row)
}
fn group_row(row: &postgres::Row) -> Result<ServerAuthorizationGroup> {
    let template: ServerAuthorizationSnapshot = decode(row.get(4))?;
    template
        .validate()
        .map_err(|_| ServerAuthorizationError::CorruptRecord)?;
    Ok(ServerAuthorizationGroup {
        group_id: row.get(0),
        display_name: row.get(1),
        revision: revision(row.get(2))?,
        template_revision: revision(row.get(3))?,
        template,
    })
}
fn load_member<C: GenericClient>(
    tx: &mut C,
    workspace: &str,
    member: &str,
) -> Result<ServerMemberAuthorization> {
    let row = tx.query_opt("SELECT c.member_id,c.group_id,c.revision,s.group_id,s.snapshot_json,s.origin_json FROM yichen_server.authorization_current c JOIN yichen_server.authorization_snapshots s USING(workspace_id,member_id,revision) WHERE c.workspace_id=$1 AND c.member_id=$2", &[&workspace, &member]).map_err(db)?.ok_or(ServerAuthorizationError::NotFound)?;
    let snapshot: ServerAuthorizationSnapshot = decode(row.get(4))?;
    snapshot
        .validate()
        .map_err(|_| ServerAuthorizationError::CorruptRecord)?;
    let group: String = row.get(1);
    if group != row.get::<_, String>(3) || group == SERVER_AUTHORIZATION_CORE_GROUP {
        return Err(ServerAuthorizationError::CorruptRecord);
    }
    Ok(ServerMemberAuthorization {
        member_id: row.get(0),
        group_id: group,
        revision: revision(row.get(2))?,
        snapshot,
        copy_origin: decode(row.get(5))?,
    })
}
fn group_members<C: GenericClient>(
    tx: &mut C,
    workspace: &str,
    group: &str,
) -> Result<Vec<ServerAuthorizationMemberRevision>> {
    tx.query("SELECT member_id,revision FROM yichen_server.authorization_current WHERE workspace_id=$1 AND group_id=$2 ORDER BY member_id LIMIT 257", &[&workspace, &group]).map_err(db)?.iter().map(|row| Ok(ServerAuthorizationMemberRevision { member_id: row.get(0), revision: revision(row.get(1))? })).collect()
}
fn copied(
    member: &str,
    group: &ServerAuthorizationGroup,
    revision: u64,
    kind: ServerAuthorizationCopyKind,
    operation: &str,
) -> ServerMemberAuthorization {
    ServerMemberAuthorization {
        member_id: member.into(),
        group_id: group.group_id.clone(),
        revision,
        snapshot: group.template.clone(),
        copy_origin: ServerAuthorizationCopyOrigin {
            kind,
            group_id: group.group_id.clone(),
            template_revision: group.template_revision,
            operation_id: operation.into(),
        },
    }
}
fn insert_snapshot<C: GenericClient>(
    tx: &mut C,
    workspace: &str,
    member: &ServerMemberAuthorization,
) -> Result<()> {
    tx.execute(
        "INSERT INTO yichen_server.authorization_snapshots VALUES($1,$2,$3,$4,$5,$6)",
        &[
            &workspace,
            &member.member_id,
            &time(member.revision)?,
            &member.group_id,
            &json(&member.snapshot)?,
            &json(&member.copy_origin)?,
        ],
    )
    .map_err(db)?;
    tx.execute("INSERT INTO yichen_server.authorization_current VALUES($1,$2,$3,$4) ON CONFLICT(workspace_id,member_id) DO UPDATE SET group_id=EXCLUDED.group_id,revision=EXCLUDED.revision", &[&workspace, &member.member_id, &member.group_id, &time(member.revision)?]).map_err(db)?;
    Ok(())
}
fn protected_change(
    owner: bool,
    before: &ServerAuthorizationSnapshot,
    after: &ServerAuthorizationSnapshot,
) -> Result<()> {
    let before = before
        .grants
        .iter()
        .find(|g| g.permission_id == SERVER_AUTHORIZATION_MODIFY);
    let after = after
        .grants
        .iter()
        .find(|g| g.permission_id == SERVER_AUTHORIZATION_MODIFY);
    if !owner && before != after {
        return Err(ServerAuthorizationError::Denied);
    }
    Ok(())
}
fn same_file_rule(before: &ServerFileAuthorizationRule, after: &ServerFileAuthorizationRule) -> bool {
    before.rule_id == after.rule_id
        && before.root_id == after.root_id
        && before.root_security_generation == after.root_security_generation
        && before.directory_anchor == after.directory_anchor
        && before.include_descendants == after.include_descendants
        && before.definition_version == after.definition_version
        && before.allow.iter().collect::<BTreeSet<_>>() == after.allow.iter().collect::<BTreeSet<_>>()
        && before.deny.iter().collect::<BTreeSet<_>>() == after.deny.iter().collect::<BTreeSet<_>>()
}
fn protected_file_change(
    owner: bool,
    before: &ServerAuthorizationSnapshot,
    after: &ServerAuthorizationSnapshot,
) -> Result<()> {
    let previous: BTreeMap<_, _> = before.file_rules.iter()
        .map(|rule| (rule.rule_id.as_str(), rule)).collect();
    if !owner && (previous.len() != after.file_rules.len()
        || after.file_rules.iter().any(|rule| previous.get(rule.rule_id.as_str())
            .is_none_or(|old| !same_file_rule(old, rule))))
    {
        return Err(ServerAuthorizationError::Denied);
    }
    Ok(())
}
fn replay<C: GenericClient>(
    tx: &mut C,
    workspace: &str,
    operation: &str,
    actor: &str,
    fingerprint: &str,
) -> Result<Option<ServerAuthorizationWriteReceipt>> {
    let Some(row) = tx.query_opt("SELECT actor_key,request_fingerprint,receipt_json FROM yichen_server.authorization_operations WHERE workspace_id=$1 AND operation_id=$2", &[&workspace, &operation]).map_err(db)? else { return Ok(None) };
    if row.get::<_, String>(0) != actor || row.get::<_, String>(1) != fingerprint {
        return Err(ServerAuthorizationError::IdempotencyConflict);
    }
    Ok(Some(decode(row.get(2))?))
}
#[allow(clippy::too_many_arguments)]
fn record_operation<C: GenericClient>(
    tx: &mut C,
    workspace: &str,
    actor: &str,
    operation: &str,
    trace: &str,
    fingerprint: &str,
    receipt: &ServerAuthorizationWriteReceipt,
    change: &str,
    now: u64,
) -> Result<()> {
    tx.execute(
        "INSERT INTO yichen_server.authorization_operations VALUES($1,$2,$3,$4,$5,$6)",
        &[
            &workspace,
            &operation,
            &actor,
            &fingerprint,
            &json(receipt)?,
            &time(now)?,
        ],
    )
    .map_err(db)?;
    tx.execute(
        "INSERT INTO yichen_server.authorization_audit VALUES($1,$2,$3,$4,$5,$6)",
        &[&workspace, &operation, &actor, &trace, &change, &time(now)?],
    )
    .map_err(db)?;
    Ok(())
}
fn audit_before<C: GenericClient>(
    tx: &mut C,
    workspace: &str,
    mutation: &ServerAuthorizationMutation,
) -> Result<serde_json::Value> {
    match mutation {
        ServerAuthorizationMutation::TransferMember { member_id, .. }
        | ServerAuthorizationMutation::EditMember { member_id, .. } => {
            Ok(serde_json::json!([load_member(tx, workspace, member_id)?]))
        }
        ServerAuthorizationMutation::CommitOverwrite { preview_id } => {
            let row = tx.query_opt("SELECT preview_json FROM yichen_server.authorization_previews WHERE workspace_id=$1 AND preview_id=$2", &[&workspace, &preview_id]).map_err(db)?.ok_or(ServerAuthorizationError::NotFound)?;
            let preview: ServerAuthorizationOverwritePreview = decode(row.get(0))?;
            let members: Result<Vec<_>> = preview
                .members
                .iter()
                .map(|m| load_member(tx, workspace, &m.member_id))
                .collect();
            Ok(serde_json::json!(members?))
        }
        ServerAuthorizationMutation::RenameGroup { group_id, .. }
        | ServerAuthorizationMutation::SaveTemplate { group_id, .. }
        | ServerAuthorizationMutation::DeleteGroup { group_id, .. } => {
            Ok(serde_json::json!(load_group(tx, workspace, group_id)?))
        }
        _ => Ok(serde_json::Value::Null),
    }
}
fn legacy_subjects<C: GenericClient>(tx: &mut C, workspace: &str) -> Result<Vec<String>> {
    Ok(tx.query("SELECT m.member_id FROM yichen_server.members m WHERE m.workspace_id=$1 AND m.role<>'owner' AND NOT EXISTS(SELECT 1 FROM yichen_server.owners o WHERE o.workspace_id=m.workspace_id AND o.person_id=m.person_id AND NOT m.account_managed) ORDER BY member_id", &[&workspace]).map_err(db)?.iter().map(|r| r.get(0)).collect())
}
fn validate_mapping<C: GenericClient>(
    tx: &mut C,
    workspace: &str,
    mappings: &[ServerAuthorizationMigrationMapping],
    legacy: &[String],
    catalog: &ServerAuthorizationCatalog,
) -> Result<()> {
    let ids: BTreeSet<_> = mappings.iter().map(|m| m.member_id.clone()).collect();
    if ids.len() != mappings.len() || ids.into_iter().collect::<Vec<_>>() != legacy {
        return Err(ServerAuthorizationError::Conflict);
    }
    for mapping in mappings {
        hex(&mapping.member_id, 32)?;
        editable_group(&mapping.group_id)?;
        load_group(tx, workspace, &mapping.group_id)?;
        catalog.validate_snapshot(&mapping.snapshot)?;
        ensure_shared_subject(tx, workspace, &mapping.member_id)?;
    }
    Ok(())
}

fn migration_groups<C: GenericClient>(
    tx: &mut C,
    workspace: &str,
    mappings: &[ServerAuthorizationMigrationMapping],
) -> Result<Vec<ServerAuthorizationGroup>> {
    let ids: BTreeSet<_> = mappings.iter().map(|m| m.group_id.as_str()).collect();
    ids.into_iter()
        .map(|id| load_group(tx, workspace, id))
        .collect()
}

fn forum_exposure<C: GenericClient>(
    tx: &mut C,
    workspace: &str,
) -> Result<Vec<ServerAuthorizationForumExposure>> {
    tx.query("SELECT b.board_id,b.display_name,v.allowed_role_ids_json,(SELECT count(*) FROM yichen_server.forum_threads t WHERE t.workspace_id=b.workspace_id AND t.board_id=b.board_id AND t.state='visible') FROM yichen_server.forum_boards b LEFT JOIN yichen_server.visibility_rules v ON v.workspace_id=b.workspace_id AND v.target_kind='forum_board' AND v.target_id=b.board_id WHERE b.workspace_id=$1 AND b.state='visible' ORDER BY b.board_id", &[&workspace]).map_err(db)?.iter().map(|row| Ok(ServerAuthorizationForumExposure { board_id: row.get(0), display_name: row.get(1), legacy_allowed_role_ids: row.get::<_, Option<String>>(2).map(decode).transpose()?.unwrap_or_default(), visible_thread_count: row.get(3) })).collect()
}
fn editable_group(value: &str) -> Result<()> {
    identifier(value)?;
    if value == SERVER_AUTHORIZATION_CORE_GROUP {
        Err(ServerAuthorizationError::Denied)
    } else {
        Ok(())
    }
}
fn member_revision(m: &ServerMemberAuthorization) -> ServerAuthorizationMemberRevision {
    ServerAuthorizationMemberRevision {
        member_id: m.member_id.clone(),
        revision: m.revision,
    }
}
fn cas(actual: u64, expected: u64) -> Result<()> {
    if actual == expected && expected > 0 {
        Ok(())
    } else {
        Err(ServerAuthorizationError::Conflict)
    }
}
fn next(value: u64) -> Result<u64> {
    let result = value
        .checked_add(1)
        .ok_or(ServerAuthorizationError::Conflict)?;
    time(result)?;
    Ok(result)
}
fn time(value: u64) -> Result<i64> {
    if value == 0 {
        return Err(ServerAuthorizationError::InvalidInput);
    }
    i64::try_from(value).map_err(|_| ServerAuthorizationError::InvalidInput)
}
fn revision(value: i64) -> Result<u64> {
    u64::try_from(value)
        .ok()
        .filter(|v| *v > 0)
        .ok_or(ServerAuthorizationError::CorruptRecord)
}
fn identifier(value: &str) -> Result<()> {
    if value.is_empty()
        || value.len() > 128
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
    {
        Err(ServerAuthorizationError::InvalidInput)
    } else {
        Ok(())
    }
}
fn visible(value: &str) -> Result<()> {
    if value.trim().is_empty() || value.chars().count() > 128 || value.chars().any(char::is_control)
    {
        Err(ServerAuthorizationError::InvalidInput)
    } else {
        Ok(())
    }
}
fn hex(value: &str, size: usize) -> Result<()> {
    if value.len() == size
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        Ok(())
    } else {
        Err(ServerAuthorizationError::InvalidInput)
    }
}
fn json<T: Serialize>(value: &T) -> Result<String> {
    serde_json::to_string(value).map_err(|_| ServerAuthorizationError::InvalidInput)
}
fn decode<T: for<'de> Deserialize<'de>>(value: String) -> Result<T> {
    serde_json::from_str(&value).map_err(|_| ServerAuthorizationError::CorruptRecord)
}
fn digest(value: &str) -> String {
    format!("{:x}", Sha256::digest(value.as_bytes()))
}
fn db<E>(_error: E) -> ServerAuthorizationError {
    ServerAuthorizationError::DatabaseFailure
}

#[cfg(test)]
mod tests {
    use super::*;

    fn directory_rule(id: &str, anchor: &str) -> ServerFileAuthorizationRule {
        ServerFileAuthorizationRule {
            rule_id: id.into(), root_id: "files".into(), root_security_generation: 1,
            directory_anchor: anchor.into(), include_descendants: true, definition_version: 1,
            allow: vec![ServerFileAction::List, ServerFileAction::Download], deny: vec![],
        }
    }

    #[test]
    fn direct_file_rule_changes_are_owner_only_but_trusted_copy_is_separate() {
        let before = ServerAuthorizationSnapshot {
            schema_version: 1, grants: vec![], file_rules: vec![directory_rule("first", "live"), directory_rule("second", "other")],
        };
        let mut reordered = before.clone();
        reordered.file_rules.reverse();
        reordered.file_rules[0].allow.reverse();
        assert!(protected_file_change(false, &before, &reordered).is_ok());
        let mut changed = before.clone();
        changed.file_rules[0].directory_anchor = "replacement".into();
        assert_eq!(protected_file_change(false, &before, &changed), Err(ServerAuthorizationError::Denied));
        assert_eq!(protected_file_change(false, &before, &ServerAuthorizationSnapshot::default()), Err(ServerAuthorizationError::Denied));
        assert!(protected_file_change(true, &before, &changed).is_ok());
        // Explicit overwrite uses a server-read template, not the direct editor
        // guard. The independent protected permission bit still applies.
        assert!(protected_change(false, &before, &changed).is_ok());
        changed.grants.push(ServerPermissionGrant { permission_id: SERVER_AUTHORIZATION_MODIFY.into(), definition_version: 1, security_epoch: 1 });
        assert_eq!(protected_change(false, &before, &changed), Err(ServerAuthorizationError::Denied));
    }

    #[test]
    fn unchanged_stale_file_bindings_and_trusted_copies_remain_inert() {
        let catalog = ServerAuthorizationCatalog::new(vec![], vec![ServerFileRootDefinition {
            root_id: "files".into(), security_generation: 1, definition_version: 1,
            published: true, directory_anchors: ["live".into()].into(),
        }]).unwrap();
        let before = ServerAuthorizationSnapshot {
            schema_version: 1, grants: vec![], file_rules: vec![directory_rule("live", "live"), directory_rule("stale", "removed")],
        };
        let mut after = before.clone();
        after.grants.push(ServerPermissionGrant { permission_id: SERVER_FORUM_MANAGE.into(), definition_version: 1, security_epoch: 1 });
        assert!(catalog.validate_snapshot_update(&before, &after).is_ok());
        assert!(catalog.validate_template_copy(&after).is_ok());
        let mut target = ServerFileAuthorizationTarget { root_id: "files".into(), root_security_generation: 1,
            definition_version: 1, directory_anchor: "live".into(), ancestor_anchors: BTreeSet::new() };
        assert!(catalog.permits_file(&after, &target, ServerFileAction::List));
        target.directory_anchor = "removed".into();
        assert!(!catalog.permits_file(&after, &target, ServerFileAction::List));
        let mut changed = after.clone();
        changed.file_rules[1].allow.push(ServerFileAction::CreateFile);
        assert_eq!(catalog.validate_snapshot_update(&before, &changed), Err(ServerAuthorizationError::Denied));
        assert_eq!(catalog.validate_snapshot(&after), Err(ServerAuthorizationError::Denied));
    }
    #[test]
    fn published_roots_reconciliation_retains_current_component_definitions() {
        let component = ServerPermissionDefinition {
            display_name: Some("Retained component".into()),
            permission_id: "component:retained:use".into(),
            definition_version: 1, security_epoch: 1,
            trusted_provider_id: "retained.author".into(),
            security_definition_id: "retained.v1".into(),
            published: true, adapter_available: true,
        };
        let current = ServerAuthorizationCatalog::new(vec![component.clone()], vec![]).expect("current component catalog");
        let root = ServerFileRootDefinition {
            root_id: "files".into(), security_generation: 1, definition_version: 1,
            published: true, directory_anchors: ["root-anchor".into()].into(),
        };
        let requested = ServerAuthorizationCatalog::new(current.definitions(), vec![root.clone()]).expect("roots-only request");
        let merged = merge_catalog(&current, requested).expect("roots-only merge");
        assert_eq!(merged.permissions[&component.permission_id], component);
        assert_eq!(merged.roots[&root.root_id], root);
        let removed = merge_catalog(&merged, ServerAuthorizationCatalog::new(merged.definitions(), vec![]).expect("root removal only")).expect("root tombstone");
        assert!(removed.permissions[&component.permission_id].published);
        assert!(!removed.roots[&root.root_id].published);
    }
    #[test]
    fn authorization_catalog_tombstones_prevent_reinstall_and_provider_takeover() {
        let definition = ServerPermissionDefinition {
            display_name: Some("Sample".into()),
            permission_id: "component:sample:use".into(),
            definition_version: 1,
            security_epoch: 1,
            trusted_provider_id: "sample.author".into(),
            security_definition_id: "sample.v1".into(),
            published: true,
            adapter_available: true,
        };
        let old = ServerAuthorizationCatalog::new(vec![definition.clone()], vec![]).expect("old");
        let tombstone = merge_catalog(
            &old,
            ServerAuthorizationCatalog::new(vec![], vec![]).expect("empty"),
        )
        .expect("tombstone");
        assert!(!tombstone.permissions[&definition.permission_id].published);
        assert!(merge_catalog(&tombstone, old.clone()).is_err());
        let mut replacement = definition.clone();
        replacement.trusted_provider_id = "different.author".into();
        assert!(
            merge_catalog(
                &old,
                ServerAuthorizationCatalog::new(vec![replacement.clone()], vec![])
                    .expect("replacement")
            )
            .is_err()
        );
        replacement.security_epoch = 2;
        let next = merge_catalog(
            &old,
            ServerAuthorizationCatalog::new(vec![replacement], vec![]).expect("replacement"),
        )
        .expect("new epoch");
        let snapshot = ServerAuthorizationSnapshot {
            schema_version: 1,
            grants: vec![ServerPermissionGrant {
                permission_id: definition.permission_id.clone(),
                definition_version: 1,
                security_epoch: 1,
            }],
            file_rules: vec![],
        };
        assert!(!next.permits(&snapshot, &definition.permission_id));
        let mut renamed = definition.clone();
        renamed.display_name = Some("Renamed only".into());
        let renamed = merge_catalog(
            &old,
            ServerAuthorizationCatalog::new(vec![renamed], vec![]).expect("renamed"),
        )
        .expect("same security epoch");
        assert!(renamed.permits(&snapshot, &definition.permission_id));
        assert_eq!(
            renamed.permissions[&definition.permission_id].security_epoch,
            1
        );
    }

    #[test]
    fn authorization_future_descendants_are_not_pre_enumerated() {
        let catalog = ServerAuthorizationCatalog::new(
            vec![],
            vec![ServerFileRootDefinition {
                root_id: "root".into(),
                security_generation: 1,
                definition_version: 1,
                published: true,
                directory_anchors: ["parent".into()].into(),
            }],
        )
        .expect("catalog");
        let snapshot = ServerAuthorizationSnapshot {
            schema_version: 1,
            grants: vec![],
            file_rules: vec![ServerFileAuthorizationRule {
                rule_id: "allow".into(),
                root_id: "root".into(),
                root_security_generation: 1,
                directory_anchor: "parent".into(),
                include_descendants: true,
                definition_version: 1,
                allow: vec![ServerFileAction::List],
                deny: vec![],
            }],
        };
        let target = ServerFileAuthorizationTarget {
            root_id: "root".into(),
            root_security_generation: 1,
            definition_version: 1,
            directory_anchor: "new-child-resolved-by-owner".into(),
            ancestor_anchors: ["parent".into()].into(),
        };
        assert!(catalog.permits_file(&snapshot, &target, ServerFileAction::List));
        let mut current_only = snapshot.clone();
        current_only.file_rules[0].include_descendants = false;
        assert!(!catalog.permits_file(&current_only, &target, ServerFileAction::List));
        let mut unpublished = catalog.clone();
        unpublished.roots.get_mut("root").expect("root").published = false;
        assert!(!unpublished.permits_file(&snapshot, &target, ServerFileAction::List));
    }

    #[test]
    fn authorization_copy_is_complete_and_independent_of_template_updates() {
        let mut group = ServerAuthorizationGroup {
            group_id: "custom".into(),
            display_name: "Custom".into(),
            revision: 1,
            template_revision: 1,
            template: ServerAuthorizationSnapshot::default(),
        };
        let member = copied(
            "member",
            &group,
            1,
            ServerAuthorizationCopyKind::Join,
            "join",
        );
        group.template.grants.push(ServerPermissionGrant {
            permission_id: SERVER_FORUM_MANAGE.into(),
            definition_version: 1,
            security_epoch: 1,
        });
        group.template_revision = 2;
        group.display_name = "Renamed".into();
        assert!(member.snapshot.grants.is_empty());
        assert_eq!(member.copy_origin.template_revision, 1);
        let overwritten = copied(
            "member",
            &group,
            2,
            ServerAuthorizationCopyKind::ManualOverwrite,
            "overwrite",
        );
        assert_eq!(overwritten.snapshot, group.template);
        assert_eq!(overwritten.copy_origin.template_revision, 2);
        assert_eq!(cas(1, 2), Err(ServerAuthorizationError::Conflict));
    }

    #[test]
    fn authorization_protected_bit_is_whole_snapshot_guard() {
        let empty = ServerAuthorizationSnapshot::default();
        let mut protected = empty.clone();
        protected.grants.push(ServerPermissionGrant {
            permission_id: SERVER_AUTHORIZATION_MODIFY.into(),
            definition_version: 1,
            security_epoch: 1,
        });
        assert_eq!(
            protected_change(false, &empty, &protected),
            Err(ServerAuthorizationError::Denied)
        );
        assert_eq!(
            protected_change(false, &protected, &empty),
            Err(ServerAuthorizationError::Denied)
        );
        assert!(protected_change(true, &protected, &empty).is_ok());
        assert!(protected_change(false, &protected, &protected).is_ok());
    }
    #[test]
    fn authorization_new_component_and_unknown_permissions_fail_closed() {
        let catalog = ServerAuthorizationCatalog::new(
            vec![ServerPermissionDefinition {
                display_name: Some("Sample".into()),
                permission_id: "component:sample:use".into(),
                definition_version: 2,
                security_epoch: 5,
                trusted_provider_id: "sample.author".into(),
                security_definition_id: "sample.definition".into(),
                published: true,
                adapter_available: true,
            }],
            vec![],
        )
        .expect("catalog");
        let mut snapshot = ServerAuthorizationSnapshot::default();
        assert!(!catalog.permits(&snapshot, "component:sample:use"));
        snapshot.grants.push(ServerPermissionGrant {
            permission_id: "component:sample:use".into(),
            definition_version: 1,
            security_epoch: 5,
        });
        assert!(!catalog.permits(&snapshot, "component:sample:use"));
        snapshot.grants[0].definition_version = 2;
        assert!(catalog.permits(&snapshot, "component:sample:use"));
        assert!(!catalog.permits(&snapshot, "module:system.mod_store:operate"));
        assert!(!catalog.permits(&snapshot, "module:server.pixel_room:manage"));
    }
    #[test]
    fn authorization_file_ancestor_deny_beats_deeper_allow_and_generation() {
        let catalog = ServerAuthorizationCatalog::new(
            vec![],
            vec![ServerFileRootDefinition {
                root_id: "root".into(),
                security_generation: 1,
                definition_version: 1,
                published: true,
                directory_anchors: ["parent".into(), "child".into()].into(),
            }],
        )
        .expect("catalog");
        let rule = |id: &str, anchor: &str, allow, deny| ServerFileAuthorizationRule {
            rule_id: id.into(),
            root_id: "root".into(),
            root_security_generation: 1,
            directory_anchor: anchor.into(),
            include_descendants: true,
            definition_version: 1,
            allow,
            deny,
        };
        let snapshot = ServerAuthorizationSnapshot {
            schema_version: 1,
            grants: vec![],
            file_rules: vec![
                rule("deny", "parent", vec![], vec![ServerFileAction::Download]),
                rule(
                    "allow",
                    "child",
                    vec![ServerFileAction::Download, ServerFileAction::List],
                    vec![],
                ),
            ],
        };
        let mut target = ServerFileAuthorizationTarget {
            root_id: "root".into(),
            root_security_generation: 1,
            definition_version: 1,
            directory_anchor: "child".into(),
            ancestor_anchors: ["parent".into()].into(),
        };
        assert!(!catalog.permits_file(&snapshot, &target, ServerFileAction::Download));
        assert!(catalog.permits_file(&snapshot, &target, ServerFileAction::List));
        assert!(!catalog.permits_file(&snapshot, &target, ServerFileAction::Delete));
        target.root_security_generation = 2;
        assert!(!catalog.permits_file(&snapshot, &target, ServerFileAction::List));
    }
    #[test]
    fn authorization_file_catalog_membership_expires_only_the_matching_rule() {
        let root = |id: &str, anchors: &[&str]| ServerFileRootDefinition { root_id: id.into(),
            security_generation: 1, definition_version: 1, published: true,
            directory_anchors: anchors.iter().map(|value| (*value).into()).collect() };
        let current = ServerAuthorizationCatalog::new(vec![], vec![root("root", &["live"]), root("other", &["other-live"])]).unwrap();
        let rule = |id: &str, root: &str, anchor: &str, allow, deny| ServerFileAuthorizationRule {
            rule_id: id.into(), root_id: root.into(), root_security_generation: 1,
            directory_anchor: anchor.into(), include_descendants: true, definition_version: 1, allow, deny,
        };
        let snapshot = ServerAuthorizationSnapshot { schema_version: 1, grants: vec![], file_rules: vec![
            rule("live", "root", "live", vec![ServerFileAction::List], vec![]),
            rule("stale-deny", "root", "removed", vec![], vec![ServerFileAction::List]),
            rule("other", "other", "other-live", vec![ServerFileAction::List], vec![]),
        ] };
        assert!(current.validate_snapshot(&snapshot).is_err(), "new writes reject withdrawn IDs");
        let mut target = ServerFileAuthorizationTarget { root_id: "root".into(), root_security_generation: 1,
            definition_version: 1, directory_anchor: "live".into(), ancestor_anchors: ["removed".into()].into() };
        assert!(current.permits_file(&snapshot, &target, ServerFileAction::List));
        target.root_id = "other".into(); target.directory_anchor = "other-live".into();
        assert!(current.permits_file(&snapshot, &target, ServerFileAction::List));
        let only_removed = ServerAuthorizationSnapshot { schema_version: 1, grants: vec![], file_rules: vec![
            rule("old", "root", "removed", vec![ServerFileAction::List], vec![]),
        ] };
        target.root_id = "root".into(); target.directory_anchor = "removed".into();
        assert!(!current.permits_file(&only_removed, &target, ServerFileAction::List));
        let mut partial = vec![root("root", &["removed", "root-only"])];
        retain_partial_anchors(&mut partial, &current);
        assert_eq!(partial[0].directory_anchors, ["live".into()].into());
        let complete = merge_catalog(&current, ServerAuthorizationCatalog::new(vec![], vec![root("root", &["new-epoch"]), root("other", &["other-live"])]).unwrap()).unwrap();
        assert!(!complete.permits_file(&snapshot, &target, ServerFileAction::List));
        assert_eq!(complete.roots["root"].directory_anchors, ["new-epoch".into()].into());
    }

    #[test]
    fn directory_model_list_candidates_distinguish_missing_and_action_specific_ancestor_deny() {
        let parent = format!("loc:{}:0000000000000001", "a".repeat(64));
        let child = format!("loc:{}:0000000000000001", "b".repeat(64));
        let unrelated = format!("loc:{}:0000000000000001", "c".repeat(64));
        let catalog = ServerAuthorizationCatalog::new(vec![], vec![ServerFileRootDefinition {
            root_id: "source".into(), security_generation: 1, definition_version: 1, published: true,
            directory_anchors: [parent.clone(), child.clone(), unrelated.clone()].into(),
        }]).unwrap();
        let rule = |id: &str, anchor: &str, allow, deny| ServerFileAuthorizationRule {
            rule_id: id.into(), root_id: "source".into(), root_security_generation: 1, definition_version: 1,
            directory_anchor: anchor.into(), include_descendants: true, allow, deny,
        };
        let target = ServerFileAuthorizationTarget { root_id: "source".into(), root_security_generation: 1,
            definition_version: 1, directory_anchor: child.clone(), ancestor_anchors: [parent.clone()].into() };
        let mut snapshot = ServerAuthorizationSnapshot { schema_version: 1, grants: vec![], file_rules: vec![
            rule("deep", &child, vec![ServerFileAction::List, ServerFileAction::Download], vec![]),
            rule("write-only", &unrelated, vec![ServerFileAction::CreateFile], vec![]),
        ] };
        assert_eq!(catalog.file_decision(&snapshot, &target, ServerFileAction::List), ServerFileActionDecision::Allow);
        let candidates = catalog.list_file_candidates(&snapshot);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].directory_anchors, [child.clone()].into());
        assert_eq!(catalog.file_decision(&snapshot, &target, ServerFileAction::Delete), ServerFileActionDecision::NoGrant);
        snapshot.file_rules.push(rule("deny-list", &parent, vec![], vec![ServerFileAction::List]));
        assert_eq!(catalog.file_decision(&snapshot, &target, ServerFileAction::List), ServerFileActionDecision::ExplicitDeny);
        assert_eq!(catalog.file_decision(&snapshot, &target, ServerFileAction::Download), ServerFileActionDecision::Allow);
        snapshot.file_rules.last_mut().unwrap().deny.push(ServerFileAction::Download);
        assert_eq!(catalog.file_decision(&snapshot, &target, ServerFileAction::Download), ServerFileActionDecision::ExplicitDeny);
        snapshot.file_rules[0].include_descendants = false;
        assert_eq!(catalog.validate_file_rule_binding(&snapshot.file_rules[0]), Err(ServerAuthorizationError::Denied));
        assert!(catalog.list_file_candidates(&snapshot).is_empty(), "loc has no non-inheriting product option");
        snapshot.file_rules[0].include_descendants = true;
        snapshot.file_rules.last_mut().unwrap().directory_anchor = format!("loc:{}:0000000000000002", "a".repeat(64));
        assert_eq!(catalog.file_decision(&snapshot, &target, ServerFileAction::List), ServerFileActionDecision::Allow,
            "a retained retired-rule reference is individually inert, not a snapshot-wide failure");
    }
}
