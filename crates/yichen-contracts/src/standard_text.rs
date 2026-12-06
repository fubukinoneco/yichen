use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::validation::validate_identifier;
use crate::{ContractValidationError, RevisionedWritePrecondition};

pub const TEXT_EDITOR_CONTRACT_VERSION: u16 = 2;
pub const TEXT_EDITOR_MAX_CONTENT_BYTES: u32 = 33_554_432;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum TextEditorFormat {
    PlainText,
    Markdown,
    RichText,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum TextEditorFeature {
    Selection,
    UndoRedo,
    MarkdownFormatting,
    RichTextFormatting,
    InlineCode,
    Link,
    List,
    CodeBlock,
    Table,
    MediaImage,
    MediaGif,
    MediaAudio,
    MediaVideo,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct TextEditorConfiguration {
    pub contract_version: u16,
    pub editor_id: String,
    pub format: TextEditorFormat,
    pub read_only: bool,
    pub enabled_features: Vec<TextEditorFeature>,
    pub max_content_bytes: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct TextEditorContent {
    pub format: TextEditorFormat,
    pub text: String,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown> | null"))]
    pub rich_document: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct TextEditorSubmission {
    pub contract_version: u16,
    pub editor_id: String,
    pub write_precondition: RevisionedWritePrecondition,
    pub content: TextEditorContent,
}

impl TextEditorConfiguration {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_contract_version(self.contract_version)?;
        validate_identifier("editor_id", &self.editor_id)?;
        if self.max_content_bytes == 0 || self.max_content_bytes > TEXT_EDITOR_MAX_CONTENT_BYTES {
            return Err(ContractValidationError::new(
                "max_content_bytes",
                "must be within the text editor content limit",
            ));
        }
        if self
            .enabled_features
            .windows(2)
            .any(|pair| pair[0] >= pair[1])
        {
            return Err(ContractValidationError::new(
                "enabled_features",
                "must be sorted and unique",
            ));
        }
        let invalid_format_feature =
            self.enabled_features
                .iter()
                .any(|feature| match self.format {
                    TextEditorFormat::PlainText => !matches!(
                        feature,
                        TextEditorFeature::Selection | TextEditorFeature::UndoRedo
                    ),
                    TextEditorFormat::Markdown => matches!(
                        feature,
                        TextEditorFeature::RichTextFormatting
                            | TextEditorFeature::InlineCode
                            | TextEditorFeature::Link
                            | TextEditorFeature::List
                            | TextEditorFeature::CodeBlock
                            | TextEditorFeature::Table
                            | TextEditorFeature::MediaImage
                            | TextEditorFeature::MediaGif
                            | TextEditorFeature::MediaAudio
                            | TextEditorFeature::MediaVideo
                    ),
                    TextEditorFormat::RichText => *feature == TextEditorFeature::MarkdownFormatting,
                });
        if invalid_format_feature {
            return Err(ContractValidationError::new(
                "enabled_features",
                "contains a feature incompatible with the selected format",
            ));
        }
        Ok(())
    }
}

impl TextEditorContent {
    pub fn validate(&self, maximum_bytes: u32) -> Result<(), ContractValidationError> {
        if maximum_bytes == 0 || maximum_bytes > TEXT_EDITOR_MAX_CONTENT_BYTES {
            return Err(ContractValidationError::new(
                "maximum_bytes",
                "must be within the text editor content limit",
            ));
        }
        if self.text.contains('\0') {
            return Err(ContractValidationError::new(
                "text",
                "must not contain null characters",
            ));
        }
        match (self.format, &self.rich_document) {
            (TextEditorFormat::RichText, Some(document)) if document.is_object() => {}
            (TextEditorFormat::RichText, _) => {
                return Err(ContractValidationError::new(
                    "rich_document",
                    "rich text requires an object document",
                ));
            }
            (_, None) => {}
            (_, Some(_)) => {
                return Err(ContractValidationError::new(
                    "rich_document",
                    "is only valid for rich text",
                ));
            }
        }
        let serialized_bytes = serde_json::to_vec(self)
            .map_err(|_| ContractValidationError::new("content", "must be serializable"))?;
        if serialized_bytes.len() > maximum_bytes as usize {
            return Err(ContractValidationError::new(
                "content",
                "exceeds the configured byte limit",
            ));
        }
        Ok(())
    }
}

impl TextEditorSubmission {
    pub fn validate_with(
        &self,
        configuration: &TextEditorConfiguration,
    ) -> Result<(), ContractValidationError> {
        configuration.validate()?;
        validate_contract_version(self.contract_version)?;
        validate_identifier("editor_id", &self.editor_id)?;
        self.write_precondition.validate()?;
        if self.editor_id != configuration.editor_id || self.content.format != configuration.format
        {
            return Err(ContractValidationError::new(
                "submission",
                "must match the editor identity and configured format",
            ));
        }
        if configuration.read_only {
            return Err(ContractValidationError::new(
                "read_only",
                "edit submissions are not allowed",
            ));
        }
        self.content.validate(configuration.max_content_bytes)
    }
}

fn validate_contract_version(version: u16) -> Result<(), ContractValidationError> {
    if version != TEXT_EDITOR_CONTRACT_VERSION {
        return Err(ContractValidationError::new(
            "contract_version",
            "is unsupported",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn configuration(format: TextEditorFormat) -> TextEditorConfiguration {
        TextEditorConfiguration {
            contract_version: TEXT_EDITOR_CONTRACT_VERSION,
            editor_id: "editor-01".to_owned(),
            format,
            read_only: false,
            enabled_features: vec![TextEditorFeature::Selection, TextEditorFeature::UndoRedo],
            max_content_bytes: 65_536,
        }
    }

    fn precondition() -> RevisionedWritePrecondition {
        RevisionedWritePrecondition {
            target_type: "journal.entry".to_owned(),
            target_id: "entry-01".to_owned(),
            expected_revision: 3,
        }
    }

    #[test]
    fn every_editing_format_uses_the_same_submission_envelope() {
        for (format, rich_document) in [
            (TextEditorFormat::PlainText, None),
            (TextEditorFormat::Markdown, None),
            (
                TextEditorFormat::RichText,
                Some(json!({"root": {"type": "root", "children": []}})),
            ),
        ] {
            let submission = TextEditorSubmission {
                contract_version: TEXT_EDITOR_CONTRACT_VERSION,
                editor_id: "editor-01".to_owned(),
                write_precondition: precondition(),
                content: TextEditorContent {
                    format,
                    text: "Example".to_owned(),
                    rich_document,
                },
            };
            assert!(submission.validate_with(&configuration(format)).is_ok());
        }
    }

    #[test]
    fn format_specific_data_cannot_cross_slices() {
        let rich_in_markdown = TextEditorContent {
            format: TextEditorFormat::Markdown,
            text: "Example".to_owned(),
            rich_document: Some(json!({"root": {}})),
        };
        assert!(rich_in_markdown.validate(65_536).is_err());

        let mut invalid_features = configuration(TextEditorFormat::PlainText);
        invalid_features
            .enabled_features
            .push(TextEditorFeature::MarkdownFormatting);
        assert!(invalid_features.validate().is_err());
    }

    #[test]
    fn read_only_and_stale_editor_identity_cannot_submit() {
        let mut config = configuration(TextEditorFormat::PlainText);
        config.read_only = true;
        let submission = TextEditorSubmission {
            contract_version: TEXT_EDITOR_CONTRACT_VERSION,
            editor_id: "editor-01".to_owned(),
            write_precondition: precondition(),
            content: TextEditorContent {
                format: TextEditorFormat::PlainText,
                text: "Example".to_owned(),
                rich_document: None,
            },
        };
        assert!(submission.validate_with(&config).is_err());

        config.read_only = false;
        let mut wrong_editor = submission;
        wrong_editor.editor_id = "editor-02".to_owned();
        assert!(wrong_editor.validate_with(&config).is_err());
    }
}
