use crate::ContractValidationError;

pub(super) const MAX_BROWSER_SERVICE_REFERENCE_BYTES: usize = 192;
pub(super) const MAX_BROWSER_SERVICE_ARTIFACT_REFS: usize = 64;
pub(super) const MAX_BROWSER_SERVICE_PAGES: usize = 64;
pub(super) const MAX_BROWSER_SERVICE_OPERATIONS: usize = 64;
pub(super) const MAX_BROWSER_SERVICE_JS_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

pub(super) fn validate_path_safe_reference(
    field: &'static str,
    value: &str,
) -> Result<(), ContractValidationError> {
    if value.is_empty() {
        return Err(ContractValidationError::new(field, "must not be empty"));
    }
    if value.len() > MAX_BROWSER_SERVICE_REFERENCE_BYTES {
        return Err(ContractValidationError::new(field, "is too long"));
    }
    if !value.is_ascii() {
        return Err(ContractValidationError::new(
            field,
            "must be an ASCII opaque reference",
        ));
    }
    if value == "."
        || value == ".."
        || value.starts_with('.')
        || value.ends_with('.')
        || value.contains("..")
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'@'))
    {
        return Err(ContractValidationError::new(
            field,
            "must be a path-safe opaque reference",
        ));
    }
    Ok(())
}

pub(super) fn validate_generation(
    field: &'static str,
    value: u64,
) -> Result<(), ContractValidationError> {
    validate_js_safe_positive_integer(field, value)
}

pub(super) fn validate_unix_ms(
    field: &'static str,
    value: u64,
) -> Result<(), ContractValidationError> {
    validate_js_safe_positive_integer(field, value)
}

fn validate_js_safe_positive_integer(
    field: &'static str,
    value: u64,
) -> Result<(), ContractValidationError> {
    if value == 0 || value > MAX_BROWSER_SERVICE_JS_SAFE_INTEGER {
        return Err(ContractValidationError::new(
            field,
            "must be a positive IEEE-754 safe integer",
        ));
    }
    Ok(())
}

pub(super) fn validate_positive_u32(
    field: &'static str,
    value: u32,
    maximum: u32,
) -> Result<(), ContractValidationError> {
    if value == 0 || value > maximum {
        return Err(ContractValidationError::new(
            field,
            "must be within the supported positive range",
        ));
    }
    Ok(())
}

pub(super) fn validate_bounded_visible_text(
    field: &'static str,
    value: &str,
    maximum_bytes: usize,
    allow_empty: bool,
) -> Result<(), ContractValidationError> {
    if (!allow_empty && value.is_empty())
        || value.len() > maximum_bytes
        || value
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\n' | '\t'))
    {
        return Err(ContractValidationError::new(
            field,
            "must be bounded visible text",
        ));
    }
    Ok(())
}

pub(super) fn validate_schema_version(value: u16) -> Result<(), ContractValidationError> {
    if value != super::BROWSER_SERVICE_SCHEMA_VERSION {
        return Err(ContractValidationError::new(
            "schema_version",
            "is not supported",
        ));
    }
    Ok(())
}
