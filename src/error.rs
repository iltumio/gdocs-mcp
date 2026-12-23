use thiserror::Error;

#[derive(Debug, Error)]
pub enum ToolError {
    /// Client-facing error (equivalent to FastMCP's `UserError`).
    /// Returned to MCP clients as a tool result with `isError: true`.
    #[error("{0}")]
    User(String),

    /// Internal/unexpected error.
    #[error("{0}")]
    Internal(String),
}

impl ToolError {
    pub fn user(msg: impl Into<String>) -> Self {
        Self::User(msg.into())
    }

    pub fn internal(msg: impl Into<String>) -> Self {
        Self::Internal(msg.into())
    }

    pub fn with_fallback(err: impl std::fmt::Display, fallback: &str) -> Self {
        Self::User(format!("{fallback}: {err}"))
    }
}

pub type ToolResult<T = String> = Result<T, ToolError>;

pub fn to_user_error<E: std::fmt::Display>(err: E, fallback: &str) -> ToolError {
    ToolError::User(format!("{fallback}: {err}"))
}
