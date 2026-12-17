use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use yichen_contracts::pdi_relay_canonical_sha256;
use yichen_server::{
    PersonalConversationActorKind, PersonalConversationAuthor,
    PersonalConversationContentPublishV1, PersonalConversationContentReceiptV1,
    PersonalConversationFilePublishV1, PersonalConversationFileReceiptV1,
    PersonalConversationGroupCreate, PersonalConversationGroupDissolve,
    PersonalConversationGroupReceipt, PersonalConversationPublish, PersonalConversationReceipt,
};

use super::{AuthenticatedInterconnectScope, Failure};

const VERSION: u16 = 4;
const CONTENT_VERSION: u16 = 3;
const GROUP_VERSION: u16 = 2;
const MAX_INTENTS: usize = 8;
const MAX_BYTES: u64 = 160_000;
const SLOT_A: &str = "pending-a.json";
const SLOT_B: &str = "pending-b.json";
static STORE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PendingIntent {
    pub request: PersonalConversationPublish,
    pub created_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_with_binding: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum GroupOperation {
    GroupCreate {
        request: PersonalConversationGroupCreate,
        author: PersonalConversationAuthor,
    },
    GroupDissolve {
        request: PersonalConversationGroupDissolve,
        author: PersonalConversationAuthor,
    },
    ManageGroupDissolve {
        request: PersonalConversationGroupDissolve,
        author: PersonalConversationAuthor,
    },
}

impl GroupOperation {
    pub(super) fn mutation_id(&self) -> &str {
        match self {
            Self::GroupCreate { request, .. } => &request.mutation_id,
            Self::GroupDissolve { request, .. } | Self::ManageGroupDissolve { request, .. } => {
                &request.mutation_id
            }
        }
    }

    pub(super) fn fingerprint(&self) -> Result<String, Failure> {
        match self {
            Self::GroupCreate { request, .. } => request.request_fingerprint(),
            Self::GroupDissolve { request, .. } | Self::ManageGroupDissolve { request, .. } => {
                request.request_fingerprint()
            }
        }
        .map_err(|_| invalid())
    }

    fn author(&self) -> &PersonalConversationAuthor {
        match self {
            Self::GroupCreate { author, .. }
            | Self::GroupDissolve { author, .. }
            | Self::ManageGroupDissolve { author, .. } => author,
        }
    }

    fn same_payload(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::GroupCreate { request: left, .. }, Self::GroupCreate { request: right, .. }) => {
                left == right
            }
            (
                Self::GroupDissolve { request: left, .. },
                Self::GroupDissolve { request: right, .. },
            )
            | (
                Self::ManageGroupDissolve { request: left, .. },
                Self::ManageGroupDissolve { request: right, .. },
            ) => left == right,
            _ => false,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PendingGroupIntent {
    pub operation: GroupOperation,
    pub created_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_with_binding: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PendingContentIntent {
    pub request: PersonalConversationContentPublishV1,
    pub request_fingerprint: String,
    pub created_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_with_binding: Option<String>,
}

#[derive(Clone,Debug,Serialize,Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PendingFileIntent {
    pub request:PersonalConversationFilePublishV1,
    pub request_fingerprint:String,
    pub created_at_ms:u64,
    #[serde(default,skip_serializing_if="Option::is_none")]
    pub created_with_binding:Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Wire {
    schema_version: u16,
    generation: u64,
    binding: String,
    intents: Vec<PendingIntent>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    group_intents: Vec<PendingGroupIntent>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    content_intents: Vec<PendingContentIntent>,
    #[serde(default,skip_serializing_if="Vec::is_empty")]
    file_intents:Vec<PendingFileIntent>,
}

impl Wire {
    fn intent_count(&self) -> usize {
        self.intents.len() + self.group_intents.len() + self.content_intents.len() + self.file_intents.len()
    }

    fn advance_publish_schema(&mut self, request: &PersonalConversationPublish, minimum: u16) {
        // Older readers must see a future version, not an invalid newest slot
        // that they could overwrite after silently selecting the older slot.
        let required = if request.reply_to_message_id.is_some() { VERSION } else { minimum };
        self.schema_version = self.schema_version.max(required);
    }

    fn contains_reply(&self) -> bool {
        self.intents.iter().map(|intent| &intent.request)
            .chain(self.content_intents.iter().map(|intent| &intent.request.request))
            .chain(self.file_intents.iter().map(|intent| &intent.request.request))
            .any(|request| request.reply_to_message_id.is_some())
    }
}

pub(super) struct PendingIntentStore {
    identity_directory: PathBuf,
    binding: String,
    principal: String,
    device: String,
    workspace: String,
    namespace: &'static str,
    context_fence: Option<String>,
}

impl PendingIntentStore {
    pub(super) fn for_scope(scope: &AuthenticatedInterconnectScope) -> Result<Self, Failure> {
        let encoded = serde_json::to_vec(&(
            "conversation.personal.pending.v1",
            &scope.native.owner_person_id,
            &scope.native.device_id,
            &scope.native.personal_workspace_id,
            &scope.native.native_principal_id,
            scope.profile.workspace_database_key(),
        ))
        .map_err(|_| invalid())?;
        Ok(Self {
            identity_directory: scope.profile.paths().identity_directory().to_owned(),
            binding: format!("{:x}", Sha256::digest(encoded)),
            principal: scope.native.native_principal_id.clone(),
            device: scope.native.device_id.clone(),
            workspace: scope.native.personal_workspace_id.clone(),
            namespace: "personal-conversation-intents",
            context_fence: None,
        })
    }

    pub(super) fn for_remote(
        scope: &AuthenticatedInterconnectScope,
        stable_namespace: &str,
        request_fence: &str,
    ) -> Result<Self, Failure> {
        if !hex(stable_namespace, 64) || !hex(request_fence, 64) {
            return Err(invalid());
        }
        let mut store = Self::for_scope(scope)?;
        let encoded = serde_json::to_vec(&(
            "conversation.personal.remote.pending.v1",
            &store.binding,
            stable_namespace,
        ))
        .map_err(|_| invalid())?;
        store.binding = format!("{:x}", Sha256::digest(encoded));
        store.namespace = "personal-conversation-remote-intents";
        store.context_fence = Some(request_fence.to_owned());
        Ok(store)
    }

    pub(super) fn groups(&self) -> Result<Vec<PendingGroupIntent>, Failure> {
        Ok(self.snapshot()?.1)
    }

    pub(super) fn snapshot(
        &self,
    ) -> Result<(Vec<PendingIntent>, Vec<PendingGroupIntent>), Failure> {
        let (intents, group_intents, _) = self.snapshot_all()?;
        Ok((intents, group_intents))
    }

    pub(super) fn snapshot_all(
        &self,
    ) -> Result<
        (
            Vec<PendingIntent>,
            Vec<PendingGroupIntent>,
            Vec<PendingContentIntent>,
        ),
        Failure,
    > {
        self.locked(|directory| {
            Ok(load(directory, self)?
                .map(|wire| (wire.intents, wire.group_intents, wire.content_intents))
                .unwrap_or_default())
        })
    }

    pub(super) fn content(
        &self,
        mutation_id: &str,
    ) -> Result<Option<PendingContentIntent>, Failure> {
        Ok(self
            .snapshot_all()?
            .2
            .into_iter()
            .find(|intent| intent.request.request.mutation_id == mutation_id))
    }

    pub(super) fn file_intents(&self)->Result<Vec<PendingFileIntent>,Failure>{
        self.locked(|directory|Ok(load(directory,self)?.map(|wire|wire.file_intents).unwrap_or_default()))
    }

    pub(super) fn file(&self,id:&str)->Result<Option<PendingFileIntent>,Failure>{
        Ok(self.file_intents()?.into_iter().find(|intent|intent.request.request.mutation_id==id))
    }

    pub(super) fn prepare_file(&self,request:PersonalConversationFilePublishV1,now:u64)->Result<PersonalConversationFilePublishV1,Failure>{
        self.validate_file(&request)?;
        self.locked(|directory|{
            let mut wire=load(directory,self)?.unwrap_or_else(||self.empty());
            let id=&request.request.mutation_id;
            if wire.intents.iter().any(|row|&row.request.mutation_id==id)
                ||wire.group_intents.iter().any(|row|row.operation.mutation_id()==id)
                ||wire.content_intents.iter().any(|row|&row.request.request.mutation_id==id){
                return Err(("conversation.personal.mutation_conflict",false));
            }
            if let Some(current)=wire.file_intents.iter().find(|row|&row.request.request.mutation_id==id){
                if current.request.request.conversation_id!=request.request.conversation_id
                    ||current.request.request.body!=request.request.body
                    ||current.request.request.reply_to_message_id!=request.request.reply_to_message_id
                    ||current.request.files!=request.files{
                    return Err(("conversation.personal.mutation_conflict",false));
                }
                return Ok(current.request.clone());
            }
            if wire.intent_count()>=MAX_INTENTS{return Err(("conversation.personal.pending_limit",false));}
            let request_fingerprint=request.request_fingerprint().map_err(|_|invalid())?;
            wire.advance_publish_schema(&request.request, CONTENT_VERSION);
            wire.file_intents.push(PendingFileIntent {request:request.clone(),request_fingerprint,created_at_ms:now,created_with_binding:self.context_fence.clone()});
            save(directory,self,wire)?;Ok(request)
        })
    }

    pub(super) fn acknowledge_file(&self,receipt:&PersonalConversationFileReceiptV1)->Result<bool,Failure>{
        let PersonalConversationFileReceiptV1::Published {version,mutation_id,request_fingerprint,message,files}=receipt else{return Ok(false);};
        self.locked(|directory|{
            let Some(mut wire)=load(directory,self)? else{return Ok(false);};
            let Some(intent)=wire.file_intents.iter().find(|row|row.request.request.mutation_id==*mutation_id) else{return Ok(false);};
            if *version!=1||*request_fingerprint!=intent.request_fingerprint
                ||!intent.request.request.matches_message(message)||*files!=intent.request.files{
                return Err(("conversation.personal.mutation_conflict",false));
            }
            wire.file_intents.retain(|row|row.request.request.mutation_id!=*mutation_id);
            save(directory,self,wire)?;Ok(true)
        })
    }

    pub(super) fn discard_known_unpublished(&self,id:&str)->Result<(),Failure>{
        self.locked(|directory|{
            let Some(mut wire)=load(directory,self)? else{return Ok(());};
            wire.intents.retain(|row|row.request.mutation_id!=id);
            wire.content_intents.retain(|row|row.request.request.mutation_id!=id);
            wire.file_intents.retain(|row|row.request.request.mutation_id!=id);
            save(directory,self,wire)
        })
    }

    pub(super) fn prepare_content(
        &self,
        request: PersonalConversationContentPublishV1,
        now: u64,
    ) -> Result<PersonalConversationContentPublishV1, Failure> {
        self.validate_content(&request)?;
        self.locked(|directory| {
            let mut wire = load(directory, self)?.unwrap_or_else(|| self.empty());
            let id = &request.request.mutation_id;
            if wire.file_intents.iter().any(|intent|intent.request.request.mutation_id==request.request.mutation_id) || wire
                .intents
                .iter()
                .any(|intent| &intent.request.mutation_id == id)
                || wire
                    .group_intents
                    .iter()
                    .any(|intent| intent.operation.mutation_id() == id)
            {
                return Err(("conversation.personal.mutation_conflict", false));
            }
            if let Some(current) = wire
                .content_intents
                .iter()
                .find(|intent| &intent.request.request.mutation_id == id)
            {
                if current.request.version != request.version
                    || current.request.request.conversation_id != request.request.conversation_id
                    || current.request.request.body != request.request.body
                    || current.request.request.reply_to_message_id != request.request.reply_to_message_id
                    || current.request.content != request.content
                {
                    return Err(("conversation.personal.mutation_conflict", false));
                }
                // A later display-name change must not rewrite an Unknown send.
                return Ok(current.request.clone());
            }
            if wire.intent_count() >= MAX_INTENTS {
                return Err(("conversation.personal.pending_limit", false));
            }
            let request_fingerprint =
                pdi_relay_canonical_sha256(&request).map_err(|_| invalid())?;
            wire.advance_publish_schema(&request.request, CONTENT_VERSION);
            wire.content_intents.push(PendingContentIntent {
                request: request.clone(),
                request_fingerprint,
                created_at_ms: now,
                created_with_binding: self.context_fence.clone(),
            });
            save(directory, self, wire)?;
            Ok(request)
        })
    }

    pub(super) fn acknowledge_content(
        &self,
        receipt: &PersonalConversationContentReceiptV1,
    ) -> Result<bool, Failure> {
        let PersonalConversationContentReceiptV1::Published {
            version,
            mutation_id,
            request_fingerprint,
            message,
        } = receipt
        else {
            return Ok(false);
        };
        self.locked(|directory| {
            let Some(mut wire) = load(directory, self)? else {
                return Ok(false);
            };
            let Some(intent) = wire
                .content_intents
                .iter()
                .find(|intent| intent.request.request.mutation_id == *mutation_id)
            else {
                return Ok(false);
            };
            let request = &intent.request.request;
            if *version != 1
                || request_fingerprint != &intent.request_fingerprint
                || !request.matches_message(&message.message)
                || message.content != intent.request.content
            {
                return Err(("conversation.personal.mutation_conflict", false));
            }
            wire.content_intents
                .retain(|intent| intent.request.request.mutation_id != *mutation_id);
            save(directory, self, wire)?;
            Ok(true)
        })
    }

    pub(super) fn group(&self, mutation_id: &str) -> Result<Option<GroupOperation>, Failure> {
        Ok(self
            .groups()?
            .into_iter()
            .find(|intent| intent.operation.mutation_id() == mutation_id)
            .map(|intent| intent.operation))
    }

    pub(super) fn prepare_group(
        &self,
        operation: GroupOperation,
        now: u64,
    ) -> Result<GroupOperation, Failure> {
        self.validate_group(&operation)?;
        self.locked(|directory| {
            let mut wire = load(directory, self)?.unwrap_or_else(|| self.empty());
            if wire.file_intents.iter().any(|intent|intent.request.request.mutation_id==operation.mutation_id()) || wire
                .intents
                .iter()
                .any(|intent| intent.request.mutation_id == operation.mutation_id())
                || wire
                    .content_intents
                    .iter()
                    .any(|intent| intent.request.request.mutation_id == operation.mutation_id())
            {
                return Err(("conversation.personal.mutation_conflict", false));
            }
            if let Some(current) = wire
                .group_intents
                .iter()
                .find(|intent| intent.operation.mutation_id() == operation.mutation_id())
            {
                if !current.operation.same_payload(&operation) {
                    return Err(("conversation.personal.mutation_conflict", false));
                }
                return Ok(current.operation.clone());
            }
            if wire.intent_count() >= MAX_INTENTS {
                return Err(("conversation.personal.pending_limit", false));
            }
            wire.schema_version = wire.schema_version.max(GROUP_VERSION);
            wire.group_intents.push(PendingGroupIntent {
                operation: operation.clone(),
                created_at_ms: now,
                created_with_binding: self.context_fence.clone(),
            });
            save(directory, self, wire)?;
            Ok(operation)
        })
    }

    /// The caller first obtained this receipt with the frozen full-request
    /// fingerprint from the same authenticated source's durable mutation ledger.
    pub(super) fn acknowledge_group(
        &self,
        receipt: &PersonalConversationGroupReceipt,
        verified_fingerprint: &str,
    ) -> Result<bool, Failure> {
        let id = match receipt {
            PersonalConversationGroupReceipt::Created { mutation_id, .. }
            | PersonalConversationGroupReceipt::Dissolved { mutation_id, .. } => mutation_id,
            PersonalConversationGroupReceipt::NotFound { .. } => return Ok(false),
        };
        self.locked(|directory| {
            let Some(mut wire) = load(directory, self)? else {
                return Ok(false);
            };
            let Some(intent) = wire
                .group_intents
                .iter()
                .find(|intent| intent.operation.mutation_id() == id)
            else {
                return Ok(false);
            };
            if intent.operation.fingerprint()? != verified_fingerprint {
                return Err(("conversation.personal.mutation_conflict", false));
            }
            let matches = match (&intent.operation, receipt) {
                (
                    GroupOperation::GroupCreate { request, author },
                    PersonalConversationGroupReceipt::Created { group, .. },
                ) => {
                    group.display_name == request.display_name
                        && group.member_count as usize == request.participants.len() + 1
                        && group.creator.actor_id == author.actor_id
                        && group.creator.actor_kind == author.actor_kind
                        && group.creator.source_device_id == author.source_device_id
                        && group.creator.source_workspace_id == author.source_workspace_id
                }
                (
                    GroupOperation::GroupDissolve { request, .. }
                    | GroupOperation::ManageGroupDissolve { request, .. },
                    PersonalConversationGroupReceipt::Dissolved {
                        conversation_id, ..
                    },
                ) => &request.conversation_id == conversation_id,
                _ => false,
            };
            if !matches {
                return Err(("conversation.personal.mutation_conflict", false));
            }
            wire.group_intents
                .retain(|intent| intent.operation.mutation_id() != id);
            save(directory, self, wire)?;
            Ok(true)
        })
    }

    pub(super) fn list(&self) -> Result<Vec<PendingIntent>, Failure> {
        Ok(self.snapshot()?.0)
    }

    pub(super) fn prepare(
        &self,
        request: PersonalConversationPublish,
        now: u64,
    ) -> Result<PersonalConversationPublish, Failure> {
        self.validate_request(&request)?;
        self.locked(|directory| {
            let mut wire = load(directory, self)?.unwrap_or_else(|| self.empty());
            if wire.file_intents.iter().any(|intent|intent.request.request.mutation_id==request.mutation_id) || wire
                .group_intents
                .iter()
                .any(|intent| intent.operation.mutation_id() == request.mutation_id)
                || wire
                    .content_intents
                    .iter()
                    .any(|intent| intent.request.request.mutation_id == request.mutation_id)
            {
                return Err(("conversation.personal.mutation_conflict", false));
            }
            if let Some(current) = wire
                .intents
                .iter()
                .find(|intent| intent.request.mutation_id == request.mutation_id)
            {
                if current.request.conversation_id != request.conversation_id
                    || current.request.body != request.body
                    || current.request.reply_to_message_id != request.reply_to_message_id
                {
                    return Err(("conversation.personal.mutation_conflict", false));
                }
                return Ok(current.request.clone());
            }
            if wire.intent_count() >= MAX_INTENTS {
                return Err(("conversation.personal.pending_limit", false));
            }
            wire.advance_publish_schema(&request, 1);
            wire.intents.push(PendingIntent {
                request: request.clone(),
                created_at_ms: now,
                created_with_binding: self.context_fence.clone(),
            });
            save(directory, self, wire)?;
            Ok(request)
        })
    }

    pub(super) fn acknowledge_published(
        &self,
        receipt: &PersonalConversationReceipt,
    ) -> Result<bool, Failure> {
        let PersonalConversationReceipt::Published {
            mutation_id,
            message,
        } = receipt
        else {
            return Ok(false);
        };
        self.locked(|directory| {
            let Some(mut wire) = load(directory, self)? else {
                return Ok(false);
            };
            let Some(intent) = wire
                .intents
                .iter()
                .find(|intent| intent.request.mutation_id == *mutation_id)
            else {
                return Ok(false);
            };
            if !intent.request.matches_message(message) {
                return Err(("conversation.personal.mutation_conflict", false));
            }
            wire.intents
                .retain(|intent| intent.request.mutation_id != *mutation_id);
            save(directory, self, wire)?;
            Ok(true)
        })
    }

    fn empty(&self) -> Wire {
        Wire {
            schema_version: if self.context_fence.is_some() {
                GROUP_VERSION
            } else {
                1
            },
            generation: 0,
            binding: self.binding.clone(),
            intents: vec![],
            group_intents: vec![],
            content_intents: vec![],
            file_intents:vec![],
        }
    }

    fn validate_content(
        &self,
        request: &PersonalConversationContentPublishV1,
    ) -> Result<(), Failure> {
        if request.version != 1 || request.content.legacy_body() != request.request.body {
            return Err(invalid());
        }
        request.content.validate_message().map_err(|_| invalid())?;
        self.validate_request(&request.request)
    }

    fn validate_file(&self,request:&PersonalConversationFilePublishV1)->Result<(),Failure>{
        if request.version!=1{return Err(invalid());}
        yichen_contracts::conversation_file_legacy_body("",&request.files).map_err(|_|invalid())?;
        self.validate_request(&request.request)
    }

    fn validate_request(&self, request: &PersonalConversationPublish) -> Result<(), Failure> {
        if !hex(&request.conversation_id, 32)
            || !hex(&request.mutation_id, 32)
            || request.reply_to_message_id.as_deref().is_some_and(|id| !hex(id, 32))
            || request.body.trim().is_empty()
            || request.body.encode_utf16().count() > 4_000
            || request.body.len() > 16_000
            || request.body.contains('\0')
        {
            return Err(invalid());
        }
        self.validate_author(&request.author)
    }

    fn validate_author(&self, author: &PersonalConversationAuthor) -> Result<(), Failure> {
        if author.actor_kind != PersonalConversationActorKind::Human
            || author.actor_id != self.principal
            || author.source_device_id != self.device
            || author.source_workspace_id != self.workspace
            || author.avatar_data_url.is_some()
            || author.display_name.trim().is_empty()
            || author.display_name.encode_utf16().count() > 128
            || author.display_name.chars().any(char::is_control)
        {
            return Err(invalid());
        }
        Ok(())
    }

    fn validate_group(&self, operation: &GroupOperation) -> Result<(), Failure> {
        let author = operation.author();
        self.validate_author(author)?;
        if !hex(operation.mutation_id(), 32) {
            return Err(invalid());
        }
        match operation {
            GroupOperation::GroupCreate { request, .. } => {
                let mut participants = std::collections::BTreeSet::new();
                if request.display_name.trim() != request.display_name
                    || request.display_name.is_empty()
                    || request.display_name.encode_utf16().count() > 128
                    || request.display_name.chars().any(char::is_control)
                    || request.participants.is_empty()
                    || request.participants.len() > 99
                    || request.participants.iter().any(|entry| {
                        !hex(
                            &entry.actor_id,
                            if entry.actor_kind == PersonalConversationActorKind::Human {
                                64
                            } else {
                                32
                            },
                        ) || !hex(&entry.source_device_id, 32)
                            || entry.source_workspace_id.is_empty()
                            || entry.source_workspace_id.len() > 512
                            || (entry.actor_kind == author.actor_kind
                                && entry.actor_id == author.actor_id
                                && entry.source_device_id == author.source_device_id
                                && entry.source_workspace_id == author.source_workspace_id)
                            || !participants.insert((
                                &entry.actor_id,
                                &entry.source_device_id,
                                &entry.source_workspace_id,
                                entry.actor_kind == PersonalConversationActorKind::Human,
                            ))
                    })
                {
                    return Err(invalid());
                }
            }
            GroupOperation::GroupDissolve { request, .. }
            | GroupOperation::ManageGroupDissolve { request, .. } => {
                if !hex(&request.conversation_id, 32) {
                    return Err(invalid());
                }
            }
        }
        operation.fingerprint()?;
        Ok(())
    }

    fn locked<T>(&self, operation: impl FnOnce(&Path) -> Result<T, Failure>) -> Result<T, Failure> {
        let _lock = STORE_LOCK.lock().map_err(|_| unavailable())?;
        reject_link(&self.identity_directory, true)?;
        let root = self
            .identity_directory
            .canonicalize()
            .map_err(|_| unavailable())?;
        let _root_handle = held_directory(&root)?;
        let parent = child_directory(&root, self.namespace)?;
        let _parent_handle = held_directory(&parent)?;
        let directory = child_directory(&parent, &self.binding)?;
        let _directory_handle = held_directory(&directory)?;
        if !directory.starts_with(&root) {
            return Err(invalid());
        }
        let _process = process_lock(&directory)?;
        operation(&directory)
    }
}

fn hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|value| value.is_ascii_digit() || (b'a'..=b'f').contains(&value))
}

fn child_directory(parent: &Path, child: &str) -> Result<PathBuf, Failure> {
    let target = parent.join(child);
    match fs::create_dir(&target) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err(unavailable()),
    }
    reject_link(&target, true)?;
    let resolved = target.canonicalize().map_err(|_| unavailable())?;
    if resolved.parent() != Some(parent) {
        return Err(invalid());
    }
    Ok(resolved)
}

fn reject_link(path: &Path, directory: bool) -> Result<(), Failure> {
    let metadata = fs::symlink_metadata(path).map_err(|_| unavailable())?;
    #[cfg(windows)]
    let linked = {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    };
    #[cfg(not(windows))]
    let linked = metadata.file_type().is_symlink();
    if linked || (directory && !metadata.is_dir()) || (!directory && !metadata.is_file()) {
        return Err(invalid());
    }
    Ok(())
}

enum Slot {
    Missing,
    Valid(Wire),
    Invalid,
    Future,
}

fn read(path: &Path, store: &PendingIntentStore) -> Slot {
    let mut options = OpenOptions::new();
    options.read(true);
    configure_checked_read(&mut options);
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Slot::Missing,
        Err(_) => return Slot::Invalid,
    };
    if validate_handle(&file, false).is_err() {
        return Slot::Invalid;
    }
    let Ok(metadata) = file.metadata() else {
        return Slot::Invalid;
    };
    if metadata.len() == 0 || metadata.len() > MAX_BYTES {
        return Slot::Invalid;
    }
    let mut bytes = Vec::new();
    if file.take(MAX_BYTES + 1).read_to_end(&mut bytes).is_err() || bytes.len() as u64 > MAX_BYTES {
        return Slot::Invalid;
    }
    #[derive(Deserialize)]
    struct Version {
        schema_version: u16,
    }
    match serde_json::from_slice::<Version>(&bytes) {
        Ok(version) if version.schema_version > VERSION => return Slot::Future,
        Ok(version) if (1..=VERSION).contains(&version.schema_version) => {}
        _ => return Slot::Invalid,
    }
    let Ok(wire) = serde_json::from_slice::<Wire>(&bytes) else {
        return Slot::Invalid;
    };
    let mut ids = std::collections::BTreeSet::<&str>::new();
    if wire.binding != store.binding
        || wire.generation == 0
        || wire.intent_count() > MAX_INTENTS
        || (wire.schema_version < CONTENT_VERSION && (!wire.content_intents.is_empty()||!wire.file_intents.is_empty()))
        || (wire.schema_version < VERSION && wire.contains_reply())
        || (wire.schema_version == 1
            && (!wire.group_intents.is_empty()
                || wire
                    .intents
                    .iter()
                    .any(|intent| intent.created_with_binding.is_some())))
        || wire.intents.iter().any(|intent| {
            intent.created_at_ms == 0
                || store.validate_request(&intent.request).is_err()
                || intent
                    .created_with_binding
                    .as_ref()
                    .is_some_and(|fence| !hex(fence, 64))
                || !ids.insert(intent.request.mutation_id.as_str())
        })
        || wire.group_intents.iter().any(|intent| {
            intent.created_at_ms == 0
                || store.validate_group(&intent.operation).is_err()
                || intent
                    .created_with_binding
                    .as_ref()
                    .is_some_and(|fence| !hex(fence, 64))
                || !ids.insert(intent.operation.mutation_id())
        })
        || wire.content_intents.iter().any(|intent| {
            intent.created_at_ms == 0
                || store.validate_content(&intent.request).is_err()
                || pdi_relay_canonical_sha256(&intent.request).map_or(true, |fingerprint| {
                    fingerprint != intent.request_fingerprint
                })
                || intent
                    .created_with_binding
                    .as_ref()
                    .is_some_and(|fence| !hex(fence, 64))
                || !ids.insert(intent.request.request.mutation_id.as_str())
        })
        || wire.file_intents.iter().any(|intent|{
            intent.created_at_ms==0||store.validate_file(&intent.request).is_err()
                ||intent.request.request_fingerprint().map_or(true,|fingerprint|fingerprint!=intent.request_fingerprint)
                ||intent.created_with_binding.as_ref().is_some_and(|fence|!hex(fence,64))
                ||!ids.insert(intent.request.request.mutation_id.as_str())
        })
    {
        return Slot::Invalid;
    }
    Slot::Valid(wire)
}

fn select<'a>(a: &'a Slot, b: &'a Slot) -> Result<Option<&'a Wire>, Failure> {
    if matches!(a, Slot::Future) || matches!(b, Slot::Future) {
        return Err(("conversation.personal.pending_version_unsupported", false));
    }
    match (a, b) {
        (Slot::Valid(a), Slot::Valid(b)) => {
            Ok(Some(if a.generation >= b.generation { a } else { b }))
        }
        (Slot::Valid(wire), _) | (_, Slot::Valid(wire)) => Ok(Some(wire)),
        (Slot::Missing, Slot::Missing) => Ok(None),
        _ => Err(invalid()),
    }
}

fn load(directory: &Path, store: &PendingIntentStore) -> Result<Option<Wire>, Failure> {
    let (a, b) = (
        read(&directory.join(SLOT_A), store),
        read(&directory.join(SLOT_B), store),
    );
    Ok(select(&a, &b)?.cloned())
}

fn save(directory: &Path, store: &PendingIntentStore, mut wire: Wire) -> Result<(), Failure> {
    let a_path = directory.join(SLOT_A);
    let b_path = directory.join(SLOT_B);
    let (a, b) = (read(&a_path, store), read(&b_path, store));
    wire.generation = select(&a, &b)?
        .map_or(0, |current| current.generation)
        .checked_add(1)
        .ok_or_else(invalid)?;
    let target = match (&a, &b) {
        (Slot::Valid(a), Slot::Valid(b)) if a.generation <= b.generation => &a_path,
        (Slot::Valid(_), Slot::Valid(_)) => &b_path,
        (Slot::Valid(_), _) => &b_path,
        (_, Slot::Valid(_)) | (Slot::Missing, Slot::Missing) => &a_path,
        _ => return Err(invalid()),
    };
    // Do not follow an invalid alternate slot that is a symlink/reparse point.
    reject_existing_file(target)?;
    let bytes = serde_json::to_vec(&wire).map_err(|_| invalid())?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(invalid());
    }
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).map_err(|_| unavailable())?;
    let temporary = directory.join(format!(".pending-{}.tmp", hex::encode(random)));
    let result = (|| {
        let mut options = OpenOptions::new();
        options.read(true).write(true).create_new(true);
        configure_new_stage(&mut options);
        let mut file = options.open(&temporary).map_err(|_| unavailable())?;
        validate_handle(&file, false)?;
        file.write_all(&bytes)
            .and_then(|()| file.sync_all())
            .map_err(|_| unavailable())?;
        // Replace a directory entry, never truncate a possibly substituted or
        // hard-linked alternate slot. The stage handle stays open throughout.
        atomic_replace_stage(&file, &temporary, target)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[cfg(windows)]
fn process_lock(directory: &Path) -> Result<File, Failure> {
    use std::os::windows::fs::OpenOptionsExt;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .access_mode(0x8000_0000 | 0x4000_0000 | 0x0001_0000)
        .share_mode(0)
        .custom_flags(0x0400_0000 | 0x0020_0000)
        .open(directory.join("pending.lock"))
        .map_err(|_| ("conversation.personal.pending_busy", false))?;
    validate_handle(&file, false)?;
    Ok(file)
}

#[cfg(not(windows))]
struct ProcessLock {
    _file: File,
    path: PathBuf,
}
#[cfg(not(windows))]
impl Drop for ProcessLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}
#[cfg(not(windows))]
fn process_lock(directory: &Path) -> Result<ProcessLock, Failure> {
    let path = directory.join("pending.lock");
    reject_existing_file(&path)?;
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|_| ("conversation.personal.pending_busy", false))?;
    Ok(ProcessLock { _file: file, path })
}

fn invalid() -> Failure {
    ("conversation.personal.pending_invalid", false)
}
fn unavailable() -> Failure {
    ("conversation.personal.pending_unavailable", false)
}

fn reject_existing_file(path: &Path) -> Result<(), Failure> {
    match fs::symlink_metadata(path) {
        Ok(_) => {
            let mut options = OpenOptions::new();
            options.read(true);
            configure_checked_read(&mut options);
            let file = options.open(path).map_err(|_| unavailable())?;
            validate_handle(&file, false)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(unavailable()),
    }
}

fn validate_handle(file: &File, directory: bool) -> Result<(), Failure> {
    let metadata = file.metadata().map_err(|_| unavailable())?;
    if (directory && !metadata.is_dir()) || (!directory && !metadata.is_file()) {
        return Err(invalid());
    }
    #[cfg(windows)]
    {
        let information = winapi_util::file::information(file).map_err(|_| unavailable())?;
        if information.file_attributes() & 0x400 != 0
            || (!directory && information.number_of_links() != 1)
        {
            return Err(invalid());
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.file_type().is_symlink() || (!directory && metadata.nlink() != 1) {
            return Err(invalid());
        }
    }
    Ok(())
}

fn held_directory(path: &Path) -> Result<File, Failure> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options
            .access_mode(0x80)
            .share_mode(0x1 | 0x2)
            .custom_flags(0x0200_0000 | 0x0020_0000);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY);
    }
    let file = options.open(path).map_err(|_| unavailable())?;
    validate_handle(&file, true)?;
    Ok(file)
}

fn configure_checked_read(options: &mut OpenOptions) {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0x1).custom_flags(0x0020_0000);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
}

fn configure_new_stage(options: &mut OpenOptions) {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options
            .access_mode(0x8000_0000 | 0x4000_0000 | 0x0001_0000)
            .share_mode(0x1 | 0x4)
            .custom_flags(0x0020_0000);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
}

#[cfg(windows)]
fn atomic_replace_stage(file: &File, temporary: &Path, target: &Path) -> Result<(), Failure> {
    use std::os::windows::fs::OpenOptionsExt;
    let before = winapi_util::file::information(file).map_err(|_| unavailable())?;
    yichen_webview_native::durable_move(temporary, target, true).map_err(|_| unavailable())?;
    let actual = OpenOptions::new()
        .read(true)
        .share_mode(0x1 | 0x2 | 0x4)
        .custom_flags(0x0020_0000)
        .open(target)
        .map_err(|_| unavailable())?;
    validate_handle(&actual, false)?;
    let after = winapi_util::file::information(&actual).map_err(|_| unavailable())?;
    if before.volume_serial_number() != after.volume_serial_number()
        || before.file_index() != after.file_index()
    {
        return Err(invalid());
    }
    Ok(())
}

#[cfg(not(windows))]
fn atomic_replace_stage(_file: &File, temporary: &Path, target: &Path) -> Result<(), Failure> {
    fs::rename(temporary, target).map_err(|_| unavailable())
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_server::{PersonalConversationAuthor, PersonalConversationMessage};

    fn fixture() -> PendingIntentStore {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.validation/pdi-20261017/phase-e-native-fixtures")
            .join(format!(
                "{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
        fs::create_dir_all(&root).unwrap();
        PendingIntentStore {
            identity_directory: root.canonicalize().unwrap(),
            binding: "a".repeat(64),
            principal: "b".repeat(64),
            device: "c".repeat(32),
            workspace: "d".repeat(32),
            namespace: "personal-conversation-intents",
            context_fence: None,
        }
    }

    fn request(store: &PendingIntentStore, id: char) -> PersonalConversationPublish {
        PersonalConversationPublish {
            conversation_id: "e".repeat(32),
            mutation_id: id.to_string().repeat(32),
            body: "synthetic human intent".into(),
            reply_to_message_id: None,
            author: PersonalConversationAuthor {
                actor_id: store.principal.clone(),
                actor_kind: PersonalConversationActorKind::Human,
                display_name: "Synthetic Human".into(),
                source_device_id: store.device.clone(),
                source_workspace_id: store.workspace.clone(),
                avatar_data_url: None,
            },
        }
    }

    fn receipt(request: &PersonalConversationPublish) -> PersonalConversationReceipt {
        PersonalConversationReceipt::Published {
            mutation_id: request.mutation_id.clone(),
            message: PersonalConversationMessage {
                message_id: "f".repeat(32),
                mutation_id: Some(request.mutation_id.clone()),
                conversation_id: request.conversation_id.clone(),
                reply_to_message_id: request.reply_to_message_id.clone(),
                body: request.body.clone(),
                created_at_ms: 2,
                author: request.author.clone(),
            },
        }
    }

    #[test]
    fn personal_conversation_pending_restart_freezes_original_author_and_payload() {
        let store = fixture();
        let mut original = request(&store, '1');
        original.reply_to_message_id = Some("a".repeat(32));
        store.prepare(original.clone(), 1).unwrap();
        let restored = PendingIntentStore {
            identity_directory: store.identity_directory.clone(),
            ..store
        };
        let mut renamed = original.clone();
        renamed.author.display_name = "Later Native Name".into();
        assert_eq!(restored.prepare(renamed, 2).unwrap(), original);
        assert_eq!(restored.list().unwrap().len(), 1);
        let mut conflict = original.clone();
        conflict.body = "different message".into();
        assert_eq!(
            restored.prepare(conflict, 3).unwrap_err().0,
            "conversation.personal.mutation_conflict"
        );
        let mut changed_reply = original.clone();
        changed_reply.reply_to_message_id = Some("b".repeat(32));
        assert_eq!(restored.prepare(changed_reply.clone(), 4).unwrap_err().0, "conversation.personal.mutation_conflict");
        assert_eq!(restored.acknowledge_published(&receipt(&changed_reply)).unwrap_err().0, "conversation.personal.mutation_conflict");
        assert_eq!(restored.list().unwrap()[0].request, original);
        assert!(restored.acknowledge_published(&receipt(&original)).unwrap());
        assert!(restored.list().unwrap().is_empty());
    }

    #[test]
    fn personal_conversation_reply_protects_only_the_upgraded_pending_ledger_from_old_readers() {
        let store = fixture();
        let directory = store.identity_directory.join(store.namespace).join(&store.binding);
        let previous = request(&store, '1');
        let content = yichen_contracts::ConversationContentV1::from_legacy_text(&previous.mutation_id, &previous.body);
        store.prepare_content(PersonalConversationContentPublishV1 { version: 1, request: previous, content }, 1).unwrap();
        let old = read(&directory.join(SLOT_A), &store);
        assert!(matches!(&old, Slot::Valid(value) if value.schema_version == 3 && !value.contains_reply()));

        let mut reply = request(&store, '2');
        reply.reply_to_message_id = Some("a".repeat(32));
        store.prepare(reply.clone(), 2).unwrap();
        let new = read(&directory.join(SLOT_B), &store);
        assert!(matches!(&new, Slot::Valid(value) if value.schema_version == 4 && value.contains_reply()));
        assert_eq!(select(&old, &Slot::Future).err(), Some(("conversation.personal.pending_version_unsupported", false)));
        let reopened = load(&directory, &store).unwrap().unwrap();
        assert_eq!(reopened.intents[0].request, reply);
        assert!(store.acknowledge_published(&receipt(&reply)).unwrap());
        let settled = load(&directory, &store).unwrap().unwrap();
        assert_eq!(settled.schema_version, 4);
        assert!(!settled.contains_reply());
        assert_eq!(settled.content_intents.len(), 1);
    }

    #[test]
    fn personal_conversation_pending_native_binding_and_limits_fail_closed() {
        let store = fixture();
        let mut forged = request(&store, '1');
        forged.author.actor_id = "0".repeat(32);
        assert!(store.prepare(forged, 1).is_err());
        let mut forged = request(&store, '1');
        forged.author.actor_kind = PersonalConversationActorKind::Ai;
        assert!(store.prepare(forged, 1).is_err());
        for id in b'1'..=b'8' {
            store.prepare(request(&store, char::from(id)), 1).unwrap();
        }
        assert_eq!(
            store.prepare(request(&store, '9'), 1).unwrap_err().0,
            "conversation.personal.pending_limit"
        );
        let other = PendingIntentStore {
            binding: "f".repeat(64),
            ..store
        };
        assert!(other.list().unwrap().is_empty());
    }

    #[test]
    fn personal_conversation_pending_partial_alternate_preserves_previous_slot() {
        let store = fixture();
        store.prepare(request(&store, '1'), 1).unwrap();
        let directory = store
            .identity_directory
            .join("personal-conversation-intents")
            .join(&store.binding);
        fs::write(directory.join(SLOT_B), b"{partial").unwrap();
        assert_eq!(store.list().unwrap().len(), 1);
        store.prepare(request(&store, '2'), 2).unwrap();
        assert_eq!(store.list().unwrap().len(), 2);
        fs::write(
            directory.join(SLOT_A),
            serde_json::to_vec(&serde_json::json!({
                "schema_version": VERSION + 1
            }))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            store.list().unwrap_err().0,
            "conversation.personal.pending_version_unsupported"
        );
    }

    #[test]
    fn personal_conversation_pending_rejects_escaped_or_non_file_slots() {
        let store = fixture();
        store.prepare(request(&store, '1'), 1).unwrap();
        let directory = store
            .identity_directory
            .join("personal-conversation-intents")
            .join(&store.binding);
        fs::create_dir(directory.join(SLOT_B)).unwrap();
        assert!(store.prepare(request(&store, '2'), 2).is_err());
        assert_eq!(store.list().unwrap().len(), 1);
    }

    #[test]
    fn personal_conversation_pending_receipt_must_match_full_original_intent() {
        let store = fixture();
        let original = request(&store, '1');
        store.prepare(original.clone(), 1).unwrap();
        for kind in ["body", "conversation", "source", "display", "mutation"] {
            let mut wrong = receipt(&original);
            let PersonalConversationReceipt::Published { message, .. } = &mut wrong else {
                unreachable!()
            };
            match kind {
                "body" => message.body = "different body".into(),
                "conversation" => message.conversation_id = "0".repeat(32),
                "source" => message.author.source_device_id = "0".repeat(32),
                "display" => message.author.display_name = "Other historical snapshot".into(),
                _ => message.mutation_id = None,
            }
            assert_eq!(
                store.acknowledge_published(&wrong).unwrap_err().0,
                "conversation.personal.mutation_conflict"
            );
            assert_eq!(store.list().unwrap().len(), 1, "{kind}");
        }
        assert!(
            !store
                .acknowledge_published(&PersonalConversationReceipt::NotFound {
                    mutation_id: original.mutation_id.clone()
                })
                .unwrap()
        );
        assert_eq!(store.list().unwrap().len(), 1);
        assert!(store.acknowledge_published(&receipt(&original)).unwrap());
        assert!(store.list().unwrap().is_empty());
    }

    #[test]
    fn personal_conversation_pending_hard_link_never_reads_or_truncates_victim() {
        let store = fixture();
        store.prepare(request(&store, '1'), 1).unwrap();
        let directory = store
            .identity_directory
            .join("personal-conversation-intents")
            .join(&store.binding);
        let victim = store.identity_directory.join("synthetic-do-not-touch.json");
        let content = fs::read(directory.join(SLOT_A)).unwrap();
        fs::write(&victim, &content).unwrap();
        fs::hard_link(&victim, directory.join(SLOT_B)).unwrap();
        assert!(matches!(
            read(&directory.join(SLOT_B), &store),
            Slot::Invalid
        ));
        assert!(store.prepare(request(&store, '2'), 2).is_err());
        assert_eq!(fs::read(&victim).unwrap(), content);
        assert_eq!(store.list().unwrap().len(), 1);
    }

    fn group_operation(store: &PendingIntentStore, id: char) -> GroupOperation {
        GroupOperation::GroupCreate {
            request: PersonalConversationGroupCreate {
                mutation_id: id.to_string().repeat(32),
                display_name: "Synthetic named group".into(),
                participants: vec![yichen_server::PersonalConversationParticipantRef {
                    actor_kind: PersonalConversationActorKind::Ai,
                    actor_id: "e".repeat(32),
                    source_device_id: "f".repeat(32),
                    source_workspace_id: "1".repeat(32),
                }],
            },
            author: request(store, id).author,
        }
    }

    fn group_receipt_for(operation: &GroupOperation) -> PersonalConversationGroupReceipt {
        let GroupOperation::GroupCreate { request, author } = operation else {
            unreachable!()
        };
        PersonalConversationGroupReceipt::Created {
            mutation_id: request.mutation_id.clone(),
            group: yichen_server::PersonalConversationGroupSummary {
                conversation_id: "2".repeat(32),
                display_name: request.display_name.clone(),
                creator: yichen_server::PersonalConversationParticipantRef {
                    actor_id: author.actor_id.clone(),
                    actor_kind: author.actor_kind,
                    source_device_id: author.source_device_id.clone(),
                    source_workspace_id: author.source_workspace_id.clone(),
                },
                member_count: 2,
                created_at_ms: 2,
            },
        }
    }

    #[test]
    fn personal_conversation_pending_v1_chat_bytes_preserved_until_atomic_group_upgrade() {
        let store = fixture();
        store.prepare(request(&store, '1'), 1).unwrap();
        let directory = store
            .identity_directory
            .join(store.namespace)
            .join(&store.binding);
        let before = fs::read(directory.join(SLOT_A)).unwrap();
        let legacy: serde_json::Value = serde_json::from_slice(&before).unwrap();
        assert_eq!(legacy["schema_version"], 1);
        assert!(legacy.get("group_intents").is_none());
        assert!(legacy["intents"][0].get("created_with_binding").is_none());
        store
            .prepare_group(group_operation(&store, '2'), 2)
            .unwrap();
        assert_eq!(fs::read(directory.join(SLOT_A)).unwrap(), before);
        let upgraded: serde_json::Value =
            serde_json::from_slice(&fs::read(directory.join(SLOT_B)).unwrap()).unwrap();
        assert_eq!(upgraded["schema_version"], 2);
        assert_eq!(store.list().unwrap().len(), 1);
        assert_eq!(store.groups().unwrap().len(), 1);
    }

    #[test]
    fn personal_conversation_pending_group_restart_freezes_full_payload_and_fingerprint() {
        let store = fixture();
        let original = store
            .prepare_group(group_operation(&store, '1'), 1)
            .unwrap();
        let restored = PendingIntentStore {
            identity_directory: store.identity_directory.clone(),
            ..store
        };
        let mut renamed = group_operation(&restored, '1');
        let GroupOperation::GroupCreate { author, .. } = &mut renamed else {
            unreachable!()
        };
        author.display_name = "Later native display".into();
        let frozen = restored.prepare_group(renamed, 2).unwrap();
        assert_eq!(frozen.author(), original.author());
        let mut changed = original.clone();
        let GroupOperation::GroupCreate { request, .. } = &mut changed else {
            unreachable!()
        };
        request.participants[0].source_device_id = "3".repeat(32);
        assert_eq!(
            restored.prepare_group(changed, 3).unwrap_err().0,
            "conversation.personal.mutation_conflict"
        );
        let receipt = group_receipt_for(&original);
        assert!(
            restored
                .acknowledge_group(&receipt, &"0".repeat(64))
                .is_err()
        );
        assert_eq!(restored.groups().unwrap().len(), 1);
        assert!(
            restored
                .acknowledge_group(&receipt, &original.fingerprint().unwrap())
                .unwrap()
        );
        assert!(restored.groups().unwrap().is_empty());
    }

    #[test]
    fn personal_conversation_pending_group_and_message_share_capacity_and_mutation_domain() {
        let store = fixture();
        store.prepare(request(&store, '1'), 1).unwrap();
        assert_eq!(
            store
                .prepare_group(group_operation(&store, '1'), 1)
                .unwrap_err()
                .0,
            "conversation.personal.mutation_conflict"
        );
        for id in b'2'..=b'8' {
            store
                .prepare_group(group_operation(&store, char::from(id)), 1)
                .unwrap();
        }
        assert_eq!(
            store.prepare(request(&store, '9'), 1).unwrap_err().0,
            "conversation.personal.pending_limit"
        );
        assert_eq!(
            store
                .prepare_group(group_operation(&store, '9'), 1)
                .unwrap_err()
                .0,
            "conversation.personal.pending_limit"
        );
    }

    #[test]
    fn personal_conversation_pending_remote_locator_fence_does_not_hide_prior_intent() {
        let mut store = fixture();
        store.namespace = "personal-conversation-remote-intents";
        store.context_fence = Some("1".repeat(64));
        let original = request(&store, '1');
        store.prepare(original.clone(), 1).unwrap();
        store
            .prepare_group(group_operation(&store, '2'), 1)
            .unwrap();
        store.context_fence = Some("2".repeat(64));
        assert_eq!(
            store.list().unwrap()[0].created_with_binding.as_deref(),
            Some("1".repeat(64).as_str())
        );
        assert_eq!(store.prepare(original.clone(), 2).unwrap(), original);
        assert_eq!(store.groups().unwrap().len(), 1);
        store.binding = "9".repeat(64);
        assert!(store.list().unwrap().is_empty());
        assert!(store.groups().unwrap().is_empty());
    }

    fn content_request(
        store: &PendingIntentStore,
        id: char,
    ) -> PersonalConversationContentPublishV1 {
        use yichen_contracts::{
            ConversationAttachmentMetadataV1, ConversationContentAttachmentV1,
            ConversationContentPartV1, ConversationContentV1, ConversationMediaRefV1,
            ConversationMemeMetadataV1, ConversationMemeVariantV1,
        };
        let content = ConversationContentV1 {
            version: 1,
            parts: vec![
                ConversationContentPartV1::Text {
                    part_id: "text-before".into(),
                    text: "before".into(),
                },
                ConversationContentPartV1::Attachment {
                    part_id: "image-1".into(),
                    attachment: ConversationContentAttachmentV1 {
                        media_ref: ConversationMediaRefV1 {
                            version: 1,
                            media_id: "a".repeat(32),
                            sha256: "b".repeat(64),
                            byte_length: 123,
                            mime_type: "image/png".into(),
                            width: 120,
                            height: 100,
                            animated: false,
                        },
                        display_name: "Synthetic meme".into(),
                        metadata: ConversationAttachmentMetadataV1 {
                            meme: Some(ConversationMemeMetadataV1 {
                                id: "m_1".into(),
                                category: "happy".into(),
                                tags: vec!["gentle".into()],
                                variant: ConversationMemeVariantV1::Small,
                            }),
                            sticker: None,
                        },
                    },
                },
                ConversationContentPartV1::Text {
                    part_id: "text-after".into(),
                    text: "after".into(),
                },
            ],
        };
        let mut request = request(store, id);
        request.body = content.legacy_body();
        PersonalConversationContentPublishV1 {
            version: 1,
            request,
            content,
        }
    }

    fn content_receipt_for(
        request: &PersonalConversationContentPublishV1,
    ) -> PersonalConversationContentReceiptV1 {
        let PersonalConversationReceipt::Published { message, .. } = receipt(&request.request)
        else {
            unreachable!()
        };
        PersonalConversationContentReceiptV1::Published {
            version: 1,
            mutation_id: request.request.mutation_id.clone(),
            request_fingerprint: pdi_relay_canonical_sha256(request).unwrap(),
            message: yichen_server::PersonalConversationContentMessageV1 {
                message,
                content: request.content.clone(),
            },
        }
    }

    #[test]
    fn personal_conversation_content_pending_upgrades_only_its_first_write_and_preserves_old_text()
    {
        let store = fixture();
        let text = request(&store, '1');
        store.prepare(text.clone(), 1).unwrap();
        let directory = store
            .identity_directory
            .join(store.namespace)
            .join(&store.binding);
        let before = fs::read(directory.join(SLOT_A)).unwrap();
        let content = content_request(&store, '2');
        store.prepare_content(content.clone(), 2).unwrap();
        assert_eq!(fs::read(directory.join(SLOT_A)).unwrap(), before);
        let upgraded: serde_json::Value =
            serde_json::from_slice(&fs::read(directory.join(SLOT_B)).unwrap()).unwrap();
        assert_eq!(upgraded["schema_version"], 3);
        assert_eq!(store.list().unwrap()[0].request, text);
        let pending = store
            .content(&content.request.mutation_id)
            .unwrap()
            .unwrap();
        assert_eq!(pending.request, content);
        assert_eq!(
            pending.request_fingerprint,
            pdi_relay_canonical_sha256(&content).unwrap()
        );
        assert!(store.acknowledge_published(&receipt(&text)).unwrap());
        assert_eq!(store.snapshot_all().unwrap().2.len(), 1);
    }

    #[test]
    fn personal_conversation_content_pending_restart_freezes_author_order_metadata_and_bytes() {
        let store = fixture();
        let original = store
            .prepare_content(content_request(&store, '1'), 1)
            .unwrap();
        let restored = PendingIntentStore {
            identity_directory: store.identity_directory.clone(),
            ..store
        };
        let mut renamed = content_request(&restored, '1');
        renamed.request.author.display_name = "Later display name".into();
        assert_eq!(restored.prepare_content(renamed, 2).unwrap(), original);
        for field in ["bytes", "tags", "order"] {
            let mut changed = original.clone();
            let yichen_contracts::ConversationContentPartV1::Attachment { attachment, .. } =
                &mut changed.content.parts[1]
            else {
                unreachable!()
            };
            match field {
                "bytes" => attachment.media_ref.sha256 = "c".repeat(64),
                "tags" => attachment
                    .metadata
                    .meme
                    .as_mut()
                    .unwrap()
                    .tags
                    .push("new".into()),
                _ => changed.content.parts.swap(0, 2),
            }
            changed.request.body = changed.content.legacy_body();
            assert_eq!(
                restored.prepare_content(changed, 3).unwrap_err().0,
                "conversation.personal.mutation_conflict",
                "{field}"
            );
        }
        assert_eq!(
            restored
                .content(&original.request.mutation_id)
                .unwrap()
                .unwrap()
                .request,
            original
        );
    }

    #[test]
    fn personal_conversation_content_pending_not_found_or_mismatched_proof_never_clears_unknown() {
        let store = fixture();
        let original = store
            .prepare_content(content_request(&store, '1'), 1)
            .unwrap();
        let not_found = PersonalConversationContentReceiptV1::NotFound {
            version: 1,
            mutation_id: original.request.mutation_id.clone(),
            request_fingerprint: pdi_relay_canonical_sha256(&original).unwrap(),
        };
        assert!(!store.acknowledge_content(&not_found).unwrap());
        for field in [
            "version",
            "fingerprint",
            "body",
            "author",
            "metadata",
            "content_bytes",
        ] {
            let mut wrong = content_receipt_for(&original);
            let PersonalConversationContentReceiptV1::Published {
                version,
                request_fingerprint,
                message,
                ..
            } = &mut wrong
            else {
                unreachable!()
            };
            match field {
                "version" => *version = 2,
                "fingerprint" => *request_fingerprint = "0".repeat(64),
                "body" => message.message.body = "different".into(),
                "author" => message.message.author.source_device_id = "0".repeat(32),
                "metadata" => {
                    let yichen_contracts::ConversationContentPartV1::Attachment {
                        attachment, ..
                    } = &mut message.content.parts[1]
                    else {
                        unreachable!()
                    };
                    attachment.metadata.meme.as_mut().unwrap().category = "forged".into();
                }
                _ => {
                    let yichen_contracts::ConversationContentPartV1::Attachment {
                        attachment, ..
                    } = &mut message.content.parts[1]
                    else {
                        unreachable!()
                    };
                    attachment.media_ref.sha256 = "0".repeat(64);
                }
            }
            assert_eq!(
                store.acknowledge_content(&wrong).unwrap_err().0,
                "conversation.personal.mutation_conflict",
                "{field}"
            );
            assert!(
                store
                    .content(&original.request.mutation_id)
                    .unwrap()
                    .is_some()
            );
        }
        assert!(
            store
                .acknowledge_content(&content_receipt_for(&original))
                .unwrap()
        );
        assert!(
            store
                .content(&original.request.mutation_id)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn personal_conversation_content_pending_shares_existing_mutation_domain_and_capacity() {
        let store = fixture();
        store
            .prepare_content(content_request(&store, '1'), 1)
            .unwrap();
        assert_eq!(
            store.prepare(request(&store, '1'), 1).unwrap_err().0,
            "conversation.personal.mutation_conflict"
        );
        assert_eq!(
            store
                .prepare_group(group_operation(&store, '1'), 1)
                .unwrap_err()
                .0,
            "conversation.personal.mutation_conflict"
        );
        store.prepare(request(&store, '2'), 1).unwrap();
        assert_eq!(
            store
                .prepare_content(content_request(&store, '2'), 1)
                .unwrap_err()
                .0,
            "conversation.personal.mutation_conflict"
        );
        store
            .prepare_group(group_operation(&store, '3'), 1)
            .unwrap();
        assert_eq!(
            store
                .prepare_content(content_request(&store, '3'), 1)
                .unwrap_err()
                .0,
            "conversation.personal.mutation_conflict"
        );
        for id in b'4'..=b'8' {
            store
                .prepare_content(content_request(&store, char::from(id)), 1)
                .unwrap();
        }
        assert_eq!(
            store
                .prepare_content(content_request(&store, '9'), 1)
                .unwrap_err()
                .0,
            "conversation.personal.pending_limit"
        );
        assert_eq!(
            store.prepare(request(&store, '9'), 1).unwrap_err().0,
            "conversation.personal.pending_limit"
        );
    }

    #[test]
    fn personal_conversation_content_pending_keeps_human_bounds_and_rejects_forged_projection() {
        let store = fixture();
        let mut original = content_request(&store, '1');
        original.content.parts.retain(|part| {
            matches!(
                part,
                yichen_contracts::ConversationContentPartV1::Attachment { .. }
            )
        });
        original.request.body = original.content.legacy_body();
        assert!(
            store.prepare_content(original.clone(), 1).is_ok(),
            "pure image retains its readable human projection"
        );
        let mut changed = content_request(&store, '2');
        changed.request.body = "different projection".into();
        assert!(store.prepare_content(changed, 1).is_err());
        let mut changed = content_request(&store, '2');
        changed.request.author.actor_kind = PersonalConversationActorKind::Ai;
        assert!(store.prepare_content(changed, 1).is_err());
        for length in [4_001, 160_001] {
            let mut changed = content_request(&store, '2');
            changed.content.parts = vec![yichen_contracts::ConversationContentPartV1::Text {
                part_id: "large-text".into(),
                text: "x".repeat(length),
            }];
            changed.request.body = changed.content.legacy_body();
            assert!(store.prepare_content(changed, 1).is_err());
        }
        let mut bounded = content_request(&store, '2');
        bounded.content.parts = vec![yichen_contracts::ConversationContentPartV1::Text {
            part_id: "bounded-text".into(),
            text: "x".repeat(4_000),
        }];
        bounded.request.body = bounded.content.legacy_body();
        assert!(store.prepare_content(bounded, 1).is_ok());
    }
}
