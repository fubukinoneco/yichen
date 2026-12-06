use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FilePickPurpose { UploadSource, DownloadDestination }

/// Display metadata and an opaque native capability, never a local path.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FileChoice {
    pub reference: String,
    pub purpose: FilePickPurpose,
    pub display_name: String,
    pub size_bytes: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picker_purpose_and_result_cannot_deserialize_renderer_supplied_paths() {
        assert!(serde_json::from_value::<FilePickPurpose>(serde_json::json!({
            "purpose": "upload_source", "path": "C:/private/file"
        })).is_err());
        let value = serde_json::to_value(FileChoice { reference: "a".repeat(64),
            purpose: FilePickPurpose::UploadSource, display_name: "file.bin".into(), size_bytes: Some(7) }).unwrap();
        assert_eq!(value.as_object().unwrap().len(), 4);
        assert!(value.get("path").is_none());
        assert!(value.get("native_locator").is_none());
    }
}
