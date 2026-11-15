use serde::Serialize;
use std::fmt;

pub type Result<T> = std::result::Result<T, ExtractError>;

#[derive(Debug, Clone, Serialize)]
pub struct ExtractError {
    pub kind: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_code: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reset_at_unix: Option<i64>,
}

impl ExtractError {
    pub fn new(kind: &str, message: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            message: message.into(),
            status_code: None,
            retry_after_seconds: None,
            reset_at_unix: None,
        }
    }
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new("invalid_request", message)
    }
}
impl fmt::Display for ExtractError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.kind, self.message)
    }
}
impl std::error::Error for ExtractError {}
impl From<serde_json::Error> for ExtractError {
    fn from(_: serde_json::Error) -> Self {
        Self::new("other", "Invalid JSON response")
    }
}
impl From<reqwest::Error> for ExtractError {
    fn from(error: reqwest::Error) -> Self {
        Self::new(
            "network",
            if error.is_timeout() {
                "Request to X timed out"
            } else {
                "Could not connect to X"
            },
        )
    }
}
impl From<std::io::Error> for ExtractError {
    fn from(error: std::io::Error) -> Self {
        Self::new("other", format!("I/O error: {}", error.kind()))
    }
}
