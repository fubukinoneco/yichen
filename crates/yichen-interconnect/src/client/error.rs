use std::fmt;

use yichen_contracts::ErrorEnvelope;

pub enum ClientError {
    Local(&'static str),
    Remote(Box<ErrorEnvelope>),
}

impl ClientError {
    #[must_use]
    pub fn code(&self) -> &str {
        match self {
            Self::Local(code) => code,
            Self::Remote(error) => &error.code,
        }
    }
}

impl From<&'static str> for ClientError {
    fn from(code: &'static str) -> Self {
        Self::Local(code)
    }
}

impl fmt::Debug for ClientError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_tuple("ClientError").field(&self.code()).finish()
    }
}

impl fmt::Display for ClientError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.code())
    }
}

impl std::error::Error for ClientError {}
