pub mod download;
pub mod files;
pub mod listing;
pub mod markdown_files;
pub mod save_path_guard;

use chrono::{DateTime, NaiveDate, NaiveDateTime, SecondsFormat, Utc};
use serde_json::{Map, Value};

use crate::error::{ToolError, ToolResult};
use crate::mcp::ToolRegistry;

pub fn register_drive_tools(registry: &mut ToolRegistry) {
    listing::register_list_documents(registry);
    listing::register_search_documents(registry);
    listing::register_list_drive_files(registry);
    listing::register_search_drive_files(registry);
    listing::register_get_document_info(registry);
    files::register_create_folder(registry);
    listing::register_list_folder_contents(registry);
    listing::register_get_folder_info(registry);
    files::register_move_file(registry);
    files::register_copy_file(registry);
    files::register_rename_file(registry);
    files::register_delete_file(registry);
    files::register_create_document(registry);
    markdown_files::register_markdown_file_tools(registry);
    files::register_create_document_from_template(registry);
    download::register_download_file(registry);
    files::register_set_file_permission(registry);
}

pub(crate) fn resolve_mime_shortcut(mime_or_shortcut: &str) -> &str {
    match mime_or_shortcut {
        "document" => "application/vnd.google-apps.document",
        "spreadsheet" => "application/vnd.google-apps.spreadsheet",
        "presentation" => "application/vnd.google-apps.presentation",
        "folder" => "application/vnd.google-apps.folder",
        "form" => "application/vnd.google-apps.form",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        other => other,
    }
}

pub(crate) fn req_str<'a>(args: &'a Value, key: &str) -> ToolResult<&'a str> {
    args.get(key)
        .and_then(|v| v.as_str())
        .ok_or_else(|| ToolError::user(format!("Missing required string parameter: {key}")))
}

pub(crate) fn req_non_empty_str<'a>(args: &'a Value, key: &str) -> ToolResult<&'a str> {
    let value = req_str(args, key)?;
    if value.is_empty() {
        return Err(ToolError::user(format!(
            "Parameter '{key}' must be a non-empty string."
        )));
    }
    Ok(value)
}

pub(crate) fn opt_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(|v| v.as_str())
}

pub(crate) fn opt_bool(args: &Value, key: &str, default: bool) -> bool {
    args.get(key).and_then(|v| v.as_bool()).unwrap_or(default)
}

pub(crate) fn opt_i64_in_range(
    args: &Value,
    key: &str,
    default: i64,
    min: i64,
    max: i64,
) -> ToolResult<i64> {
    let val = match args.get(key) {
        None | Some(Value::Null) => default,
        Some(v) => v
            .as_i64()
            .ok_or_else(|| ToolError::user(format!("Parameter '{key}' must be an integer.")))?,
    };
    if val < min || val > max {
        return Err(ToolError::user(format!(
            "Parameter '{key}' must be between {min} and {max}."
        )));
    }
    Ok(val)
}

pub(crate) fn opt_enum<'a>(
    args: &'a Value,
    key: &str,
    default: &'a str,
    allowed: &[&str],
) -> ToolResult<&'a str> {
    let val = opt_str(args, key).unwrap_or(default);
    if !allowed.contains(&val) {
        return Err(ToolError::user(format!(
            "Invalid value '{val}' for '{key}'. Expected one of: {}",
            allowed.join(", ")
        )));
    }
    Ok(val)
}

pub(crate) fn req_enum<'a>(args: &'a Value, key: &str, allowed: &[&str]) -> ToolResult<&'a str> {
    let val = req_str(args, key)?;
    if !allowed.contains(&val) {
        return Err(ToolError::user(format!(
            "Invalid value '{val}' for '{key}'. Expected one of: {}",
            allowed.join(", ")
        )));
    }
    Ok(val)
}

/// Parses an ISO 8601 date or timestamp into an RFC 3339 UTC string with milliseconds,
/// matching JavaScript `new Date(input).toISOString()`.
pub(crate) fn parse_iso_date_to_utc(input: &str) -> ToolResult<String> {
    let trimmed = input.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Ok(dt
            .with_timezone(&Utc)
            .to_rfc3339_opts(SecondsFormat::Millis, true));
    }
    for fmt in [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S",
    ] {
        if let Ok(ndt) = NaiveDateTime::parse_from_str(trimmed, fmt) {
            return Ok(ndt.and_utc().to_rfc3339_opts(SecondsFormat::Millis, true));
        }
    }
    if let Ok(nd) = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d")
        && let Some(ndt) = nd.and_hms_opt(0, 0, 0)
    {
        return Ok(ndt.and_utc().to_rfc3339_opts(SecondsFormat::Millis, true));
    }
    Err(ToolError::user(format!(
        "Invalid date format for modifiedAfter: \"{input}\". Expected ISO 8601 format (e.g., \"2024-01-01\")."
    )))
}

pub(crate) fn owner_display_name(file: &Value) -> Value {
    match file
        .get("owners")
        .and_then(|o| o.as_array())
        .and_then(|a| a.first())
        .and_then(|o| o.get("displayName"))
        .and_then(|d| d.as_str())
        .filter(|s| !s.is_empty())
    {
        Some(name) => Value::String(name.to_string()),
        None => Value::Null,
    }
}

pub(crate) fn parse_size_number(val: Option<&Value>) -> Value {
    match val {
        Some(Value::Number(n)) => Value::Number(n.clone()),
        Some(Value::String(s)) => {
            if let Ok(i) = s.parse::<i64>() {
                Value::Number(i.into())
            } else if let Ok(f) = s.parse::<f64>() {
                serde_json::Number::from_f64(f)
                    .map(Value::Number)
                    .unwrap_or(Value::Null)
            } else {
                Value::Null
            }
        }
        _ => Value::Null,
    }
}

pub(crate) fn insert_if_present(map: &mut Map<String, Value>, key: &str, value: Option<&Value>) {
    if let Some(v) = value
        && !v.is_null()
    {
        map.insert(key.to_string(), v.clone());
    }
}

pub(crate) fn pretty_json(value: &Value) -> ToolResult<String> {
    serde_json::to_string_pretty(value)
        .map_err(|e| ToolError::internal(format!("Failed to serialize response: {e}")))
}
