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
