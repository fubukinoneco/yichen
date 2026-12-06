use std::fmt;

const MAX_IDENTIFIER_LENGTH: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContractValidationError {
    field: &'static str,
    reason: &'static str,
}

impl ContractValidationError {
    pub(crate) const fn new(field: &'static str, reason: &'static str) -> Self {
        Self { field, reason }
    }

    pub const fn field(&self) -> &'static str {
        self.field
    }

    pub const fn reason(&self) -> &'static str {
        self.reason
    }
}

impl fmt::Display for ContractValidationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} {}", self.field, self.reason)
    }
}

impl std::error::Error for ContractValidationError {}

pub(crate) fn validate_identifier(
    field: &'static str,
    value: &str,
) -> Result<(), ContractValidationError> {
    if value.is_empty() {
        return Err(ContractValidationError::new(field, "must not be empty"));
    }
    if value.len() > MAX_IDENTIFIER_LENGTH {
        return Err(ContractValidationError::new(field, "is too long"));
    }
    if !value.is_ascii() || value.chars().any(char::is_whitespace) {
        return Err(ContractValidationError::new(
            field,
            "must be ASCII without whitespace",
        ));
    }
    Ok(())
}

pub(crate) fn validate_namespace(
    field: &'static str,
    value: &str,
) -> Result<(), ContractValidationError> {
    validate_identifier(field, value)?;

    let mut segments = value.split('.');
    let Some(first) = segments.next() else {
        return Err(ContractValidationError::new(
            field,
            "must use a dotted namespace",
        ));
    };
    let Some(second) = segments.next() else {
        return Err(ContractValidationError::new(
            field,
            "must use a dotted namespace",
        ));
    };

    if !valid_namespace_segment(first)
        || !valid_namespace_segment(second)
        || segments.any(|segment| !valid_namespace_segment(segment))
    {
        return Err(ContractValidationError::new(
            field,
            "must contain lowercase alphanumeric or underscore segments",
        ));
    }
    Ok(())
}

fn valid_namespace_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

#[cfg(test)]
mod tests {
    use super::{validate_identifier, validate_namespace};

    #[test]
    fn stable_namespace_requires_two_lowercase_segments() {
        assert!(validate_namespace("code", "identity.invalid_password").is_ok());
        assert!(validate_namespace("code", "identity").is_err());
        assert!(validate_namespace("code", "Identity.invalid").is_err());
        assert!(validate_namespace("code", "identity..invalid").is_err());
    }

    #[test]
    fn transport_identifier_rejects_whitespace() {
        assert!(validate_identifier("command_id", "cmd-01").is_ok());
        assert!(validate_identifier("command_id", "cmd 01").is_err());
    }
}
