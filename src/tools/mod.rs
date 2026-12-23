pub mod calendar;
pub mod docs;
pub mod drive;
pub mod gmail;
pub mod script;
pub mod sheets;
pub mod utils;

use std::collections::HashSet;

use crate::error::{ToolError, ToolResult};
use crate::mcp::ToolRegistry;

pub const TOOL_GROUPS: &[&str] = &[
    "docs",
    "drive",
    "sheets",
    "utils",
    "gmail",
    "calendar",
    "script",
];

pub fn parse_enabled_tool_groups(raw: Option<&str>) -> ToolResult<Vec<String>> {
    let env_val;
    let effective = match raw {
        Some(v) => Some(v),
        None => {
            env_val = std::env::var("MCP_TOOL_GROUPS").ok();
            env_val.as_deref()
        }
    };

    let Some(text) = effective.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(TOOL_GROUPS.iter().map(|s| s.to_string()).collect());
    };

    let requested: Vec<String> = text
        .split(',')
        .map(|g| g.trim().to_ascii_lowercase())
        .filter(|g| !g.is_empty())
        .collect();

    if requested.is_empty() || requested.iter().any(|g| g == "all") {
        return Ok(TOOL_GROUPS.iter().map(|s| s.to_string()).collect());
    }

    let valid: HashSet<&str> = TOOL_GROUPS.iter().copied().collect();
    let unknown: Vec<&str> = requested
        .iter()
        .map(String::as_str)
        .filter(|g| !valid.contains(g))
        .collect();
    if !unknown.is_empty() {
        return Err(ToolError::user(format!(
            "Unknown MCP_TOOL_GROUPS value(s): {}. Valid groups: {}",
            unknown.join(", "),
            TOOL_GROUPS.join(", ")
        )));
    }

    let selected: HashSet<&str> = requested.iter().map(String::as_str).collect();
    Ok(TOOL_GROUPS
        .iter()
        .copied()
        .filter(|g| selected.contains(g))
        .map(String::from)
        .collect())
}

pub fn register_all_tools(registry: &mut ToolRegistry, enabled_groups: &[String]) {
    for group in enabled_groups {
        match group.as_str() {
            "docs" => docs::register_docs_tools(registry),
            "drive" => drive::register_drive_tools(registry),
            "sheets" => sheets::register_sheets_tools(registry),
            "utils" => utils::register_utils_tools(registry),
            "gmail" => gmail::register_gmail_tools(registry),
            "calendar" => calendar::register_calendar_tools(registry),
            "script" => script::register_script_tools(registry),
            _ => {}
        }
    }
}
