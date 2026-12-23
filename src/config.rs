use std::path::PathBuf;

use crate::auth::get_config_dir;
use crate::error::{ToolError, ToolResult};

/// Parses `MCP_STATELESS` env var (or explicit value).
/// Stateless mode disables httpStream session tracking so the server survives
/// serverless scale-to-zero without losing MCP sessions.
pub fn parse_stateless_flag(value: Option<&str>) -> bool {
    let owned;
    let raw = match value {
        Some(v) => v,
        None => {
            owned = std::env::var("MCP_STATELESS").unwrap_or_default();
            &owned
        }
    };
    let normalized = raw.trim().to_ascii_lowercase();
    normalized == "true" || normalized == "1"
}

pub fn is_remote_mode() -> bool {
    std::env::var("MCP_TRANSPORT").ok().as_deref() == Some("httpStream")
}

pub fn allowed_domains() -> Vec<String> {
    std::env::var("ALLOWED_DOMAINS")
        .unwrap_or_default()
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

pub struct TokenStore {
    pub path: PathBuf,
    /// Chosen by the operator, so failing to use it must stop the server.
    pub required: bool,
}

/// Where remote mode keeps users' tokens: `TOKEN_STORE_PATH`, or a file in the
/// config directory. `None` without `TOKEN_ENCRYPTION_KEY`, because a random key
/// could not decrypt them after a restart.
pub fn token_store(has_encryption_key: bool) -> ToolResult<Option<TokenStore>> {
    let configured = std::env::var("TOKEN_STORE_PATH")
        .ok()
        .filter(|s| !s.is_empty());
    match (configured, has_encryption_key) {
        (Some(_), false) => Err(ToolError::user(
            "TOKEN_STORE_PATH needs TOKEN_ENCRYPTION_KEY to encrypt the tokens.",
        )),
        (None, false) => Ok(None),
        (Some(path), true) => Ok(Some(TokenStore {
            path: path.into(),
            required: true,
        })),
        (None, true) => Ok(get_config_dir().ok().map(|dir| TokenStore {
            path: dir.join("remote-tokens.json"),
            required: false,
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stateless_flag_parsing() {
        assert!(parse_stateless_flag(Some("true")));
        assert!(parse_stateless_flag(Some(" TRUE ")));
        assert!(parse_stateless_flag(Some("1")));
        assert!(!parse_stateless_flag(Some("false")));
        assert!(!parse_stateless_flag(Some("0")));
        assert!(!parse_stateless_flag(Some("")));
    }
}
