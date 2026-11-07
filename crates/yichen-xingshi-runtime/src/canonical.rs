use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::{XingshiFormalError, XingshiFormalErrorKind};

pub(crate) fn canonical_json_bytes<T: Serialize>(value: &T) -> Result<Vec<u8>, XingshiFormalError> {
    let value = serde_json::to_value(value)
        .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))?;
    let mut output = Vec::new();
    write_value(&value, &mut output)?;
    Ok(output)
}

pub(crate) fn canonical_value_bytes(value: &Value) -> Result<Vec<u8>, XingshiFormalError> {
    let mut output = Vec::new();
    write_value(value, &mut output)?;
    Ok(output)
}

pub(crate) fn canonical_sha256<T: Serialize>(value: &T) -> Result<String, XingshiFormalError> {
    Ok(sha256_bytes(&canonical_json_bytes(value)?))
}

pub(crate) fn sha256_bytes(value: &[u8]) -> String {
    format!("{:x}", Sha256::digest(value))
}

pub(crate) fn sha256_parts(parts: &[&str]) -> String {
    let mut digest = Sha256::new();
    for part in parts {
        let bytes = part.as_bytes();
        digest.update((bytes.len() as u64).to_be_bytes());
        digest.update(bytes);
    }
    format!("{:x}", digest.finalize())
}

fn write_value(value: &Value, output: &mut Vec<u8>) -> Result<(), XingshiFormalError> {
    match value {
        Value::Null => output.extend_from_slice(b"null"),
        Value::Bool(value) => {
            output.extend_from_slice(if *value { b"true" } else { b"false" });
        }
        Value::Number(value) => output.extend_from_slice(value.to_string().as_bytes()),
        Value::String(value) => {
            serde_json::to_writer(output, value)
                .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))?;
        }
        Value::Array(values) => {
            output.push(b'[');
            for (index, value) in values.iter().enumerate() {
                if index > 0 {
                    output.push(b',');
                }
                write_value(value, output)?;
            }
            output.push(b']');
        }
        Value::Object(values) => {
            output.push(b'{');
            let mut keys = values.keys().collect::<Vec<_>>();
            keys.sort_unstable();
            for (index, key) in keys.into_iter().enumerate() {
                if index > 0 {
                    output.push(b',');
                }
                serde_json::to_writer(&mut *output, key).map_err(|_| {
                    XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity)
                })?;
                output.push(b':');
                write_value(
                    values.get(key).ok_or_else(|| {
                        XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity)
                    })?,
                    output,
                )?;
            }
            output.push(b'}');
        }
    }
    Ok(())
}
