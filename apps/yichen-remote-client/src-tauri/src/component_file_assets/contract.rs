use serde::{Deserialize, Serialize};
use serde_json::Value;
use yichen_contracts::{SystemFilePickerRequest, SystemSaveFileRequest, SystemSaveFileResult};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LocalSaveRequest {
    pub suggested_name: String,
    pub format: String,
    pub mime_type: String,
    pub size_bytes: u32,
}

impl LocalSaveRequest {
    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        if self.size_bytes > yichen_contracts::SYSTEM_SAVE_FILE_MAX_BYTES as u32 {
            return Err("file_picker.save_invalid");
        }
        // The original contract validates names, format and MIME without
        // allocating the declared body or opening a dialog.
        SystemSaveFileRequest { suggested_name: self.suggested_name.clone(), format: self.format.clone(),
            mime_type: self.mime_type.clone(), bytes: vec![] }
            .validate().map_err(|_| "file_picker.save_invalid")
    }
}

#[derive(Serialize)]
pub(crate) struct LocalSaveBegin {
    pub save_id: Option<String>,
    pub result: Option<SystemSaveFileResult>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Select { request: SystemFilePickerRequest }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Enumerate { reference: String, recursive: bool, extensions: Vec<String>, max_items: u16 }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Read { reference: String, offset: u64, max_bytes: u32 }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Asset { asset_id: String, reference: String }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct References { references: Vec<String> }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveChunk { save_id: String, offset: u32, bytes: Vec<u8> }
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveFinish { save_id: String }

pub(crate) enum FileOperation {
    Select(SystemFilePickerRequest),
    Enumerate { reference: String, recursive: bool, extensions: Vec<String>, max_items: u16 },
    Read { reference: String, offset: u64, max_bytes: u32 },
    PrepareAsset { asset_id: String, reference: String },
    Release(Vec<String>),
    Renew(Vec<String>),
    SaveBegin(LocalSaveRequest),
    SaveChunk { save_id: String, offset: u32, bytes: Vec<u8> },
    SaveFinish(String),
}

fn decode<T: serde::de::DeserializeOwned>(args: &Value) -> Result<T, &'static str> {
    serde_json::from_value(args.clone()).map_err(|_| "component.port_request_invalid")
}

pub(crate) fn parse(method: &str, args: &Value) -> Result<FileOperation, &'static str> {
    match method {
        "fileSelect" => Ok(FileOperation::Select(decode::<Select>(args)?.request)),
        "fileEnumerate" => {
            let request = decode::<Enumerate>(args)?;
            Ok(FileOperation::Enumerate { reference: request.reference, recursive: request.recursive,
                extensions: request.extensions, max_items: request.max_items })
        }
        "fileRead" => {
            let request = decode::<Read>(args)?;
            Ok(FileOperation::Read { reference: request.reference, offset: request.offset, max_bytes: request.max_bytes })
        }
        "filePrepareAsset" => {
            let request = decode::<Asset>(args)?;
            Ok(FileOperation::PrepareAsset { asset_id: request.asset_id, reference: request.reference })
        }
        "fileRelease" => Ok(FileOperation::Release(decode::<References>(args)?.references)),
        "fileRenew" => Ok(FileOperation::Renew(decode::<References>(args)?.references)),
        "fileSaveBegin" => Ok(FileOperation::SaveBegin(decode(args)?)),
        "fileSaveChunk" => {
            let request = decode::<SaveChunk>(args)?;
            if request.bytes.is_empty() || request.bytes.len() > 32_768 { return Err("file_picker.save_invalid"); }
            Ok(FileOperation::SaveChunk { save_id: request.save_id, offset: request.offset, bytes: request.bytes })
        }
        "fileSaveFinish" => Ok(FileOperation::SaveFinish(decode::<SaveFinish>(args)?.save_id)),
        _ => Err("remote.capability_forbidden"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn closed_methods_never_accept_path_owner_or_arbitrary_wire_arguments() {
        assert!(parse("fileRead", &json!({"reference":"a","offset":0,"max_bytes":1,"path":"C:/owner"})).is_err());
        assert!(parse("fileSelect", &json!({"selected_paths":["C:/owner"]})).is_err());
        assert!(parse("invoke", &json!({"operation":"system_file_picker.read"})).is_err());
        assert!(parse("filePrepareAsset", &json!({"asset_id":"asset","reference":"a","member_id":"other"})).is_err());
        assert!(parse("fileSaveChunk", &json!({"save_id":"save","offset":0,"bytes":[0,256]})).is_err());
    }
}
