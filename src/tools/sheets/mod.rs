pub mod comment_anchor;
mod comments;
mod conditional;
mod core_ops;
mod formatting;
mod layout;
mod tables_charts;

use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::error::{ToolError, ToolResult};
use crate::mcp::ToolRegistry;

pub fn register_sheets_tools(registry: &mut ToolRegistry) {
    core_ops::register(registry);
    formatting::register(registry);
    layout::register(registry);
    conditional::register(registry);
    comments::register(registry);
    tables_charts::register(registry);
}

pub(super) fn parse_args<T: DeserializeOwned>(args: Value) -> ToolResult<T> {
    serde_json::from_value(args).map_err(|e| ToolError::user(format!("Invalid parameters: {e}")))
}

pub(super) fn validate_cell_values(
    values: &[Vec<Value>],
    max_rows: Option<usize>,
    max_cols: Option<usize>,
) -> ToolResult<()> {
    if let Some(max_r) = max_rows
        && values.len() > max_r
    {
        return Err(ToolError::user(format!(
            "values must contain at most {max_r} rows."
        )));
    }
    for row in values {
        if let Some(max_c) = max_cols
            && row.len() > max_c
        {
            return Err(ToolError::user(format!(
                "Each row must contain at most {max_c} columns."
            )));
        }
        for cell in row {
            match cell {
                Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
                _ => {
                    return Err(ToolError::user(
                        "Cell values must be strings, numbers, booleans, or null.",
                    ));
                }
            }
        }
    }
    Ok(())
}

pub(super) fn validate_value_input_option(opt: &str) -> ToolResult<()> {
    match opt {
        "RAW" | "USER_ENTERED" => Ok(()),
        _ => Err(ToolError::user(format!(
            "Invalid valueInputOption \"{opt}\". Must be RAW or USER_ENTERED."
        ))),
    }
}

pub(super) fn validate_non_empty(value: &str, field_name: &str) -> ToolResult<()> {
    if value.is_empty() {
        return Err(ToolError::user(format!("{field_name} must not be empty.")));
    }
    Ok(())
}

pub(super) fn rgba_to_hex(color: &Value) -> Option<String> {
    if color.is_null() || !color.is_object() {
        return None;
    }
    let r = (color.get("red").and_then(|v| v.as_f64()).unwrap_or(0.0) * 255.0).round() as u8;
    let g = (color.get("green").and_then(|v| v.as_f64()).unwrap_or(0.0) * 255.0).round() as u8;
    let b = (color.get("blue").and_then(|v| v.as_f64()).unwrap_or(0.0) * 255.0).round() as u8;
    Some(format!("#{r:02X}{g:02X}{b:02X}"))
}

pub(super) fn col_index_to_letters(index: i64) -> String {
    let mut s = String::new();
    let mut i = index;
    while i >= 0 {
        let ch = (b'A' + (i % 26) as u8) as char;
        s.insert(0, ch);
        i = (i / 26) - 1;
    }
    s
}
