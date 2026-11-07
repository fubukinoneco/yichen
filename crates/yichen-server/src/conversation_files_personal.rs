use super::*;
use yichen_contracts::{
    ConversationFileAttachmentV1, ConversationFileMetadataPageV1, ConversationFilePrepareResultV1,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonalConversationFilePublishV1 {
    pub version: u16,
    pub request: PersonalConversationPublish,
    pub files: Vec<ConversationFileAttachmentV1>,
}
impl PersonalConversationFilePublishV1 {
    pub fn request_fingerprint(&self) -> Result<String, ServerConversationError> {
        personal_file_fingerprint(&self.request, &self.files)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum PersonalConversationFileReceiptV1 {
    Published {
        version: u16,
        mutation_id: String,
        request_fingerprint: String,
        message: PersonalConversationMessage,
        files: Vec<ConversationFileAttachmentV1>,
    },
    NotFound {
        version: u16,
        mutation_id: String,
        request_fingerprint: String,
    },
}

pub(super) fn personal_file_fingerprint(
    request: &PersonalConversationPublish,
    files: &[ConversationFileAttachmentV1],
) -> Result<String, ServerConversationError> {
    yichen_contracts::pdi_relay_canonical_sha256(&("yichen.conversation.files.v1", request, files))
        .map_err(|_| ServerConversationError::invalid())
}

impl PostgresConversationStore {
    pub fn personal_file_prepare<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        conversation: &str,
        now: u64,
    ) -> Result<ConversationFilePrepareResultV1, ServerConversationError> {
        self.personal_transaction(principal, admission, now, |tx, context| {
            let thread = load_personal_thread(tx, context, conversation, false)?;
            super::super::files::reject_ai_file_target(
                tx,
                &context.scope_id,
                &thread,
                &context.human_actor_id,
            )?;
            Ok(ConversationFilePrepareResultV1 {
                version: 1,
                conversation_id: conversation.into(),
            })
        })
    }

    pub fn personal_file_publish<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        value: &PersonalConversationFilePublishV1,
        now: u64,
    ) -> Result<PersonalConversationFileReceiptV1, ServerConversationError> {
        if value.version != 1 {
            return Err(ServerConversationError::invalid());
        }
        yichen_contracts::conversation_file_legacy_body("", &value.files)
            .map_err(|_| ServerConversationError::invalid())?;
        let fingerprint = value.request_fingerprint()?;
        let receipt = self.personal_publish_with_files(
            principal,
            admission,
            &value.request,
            now,
            Some(&value.files),
        )?;
        match receipt {
            PersonalConversationReceipt::Published {
                mutation_id,
                message,
            } => Ok(PersonalConversationFileReceiptV1::Published {
                version: 1,
                mutation_id,
                request_fingerprint: fingerprint,
                message,
                files: value.files.clone(),
            }),
            _ => Err(ServerConversationError::corrupt()),
        }
    }

    pub fn personal_file_receipt<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        mutation: &str,
        fingerprint: &str,
        now: u64,
    ) -> Result<PersonalConversationFileReceiptV1, ServerConversationError> {
        if !identifier(mutation, 256) || !lower_hex(fingerprint, 64) {
            return Err(ServerConversationError::invalid());
        }
        self.personal_transaction(principal, admission, now, |tx, context| {
            match personal_human_receipt(tx, context, principal, mutation)? {
                None => Ok(PersonalConversationFileReceiptV1::NotFound {
                    version: 1,
                    mutation_id: mutation.into(),
                    request_fingerprint: fingerprint.into(),
                }),
                Some((saved, message)) => {
                    if saved != fingerprint {
                        return Err(personal_conflict());
                    }
                    let files = super::super::files::load_files(
                        tx,
                        &context.scope_id,
                        &message.message_id,
                    )?;
                    if files.is_empty() {
                        return Err(personal_conflict());
                    }
                    Ok(PersonalConversationFileReceiptV1::Published {
                        version: 1,
                        mutation_id: mutation.into(),
                        request_fingerprint: fingerprint.into(),
                        message,
                        files,
                    })
                }
            }
        })
    }

    pub fn personal_file_metadata<A: PersonalConversationAdmission>(
        &self,
        principal: &PersonalConversationPrincipal,
        admission: &A,
        conversation: &str,
        ids: &[String],
        now: u64,
    ) -> Result<ConversationFileMetadataPageV1, ServerConversationError> {
        self.personal_transaction(principal, admission, now, |tx, context| {
            load_personal_thread(tx, context, conversation, false)?;
            super::super::files::metadata(tx, &context.scope_id, conversation, ids)
        })
    }
}
