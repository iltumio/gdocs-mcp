use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::error::ToolError;
use crate::mcp::ToolRegistry;
use crate::sheets_helpers;
use crate::types::spreadsheet_id_prop;

use super::{col_index_to_letters, parse_args, rgba_to_hex};

pub fn register(registry: &mut ToolRegistry) {
    register_get_conditional_formatting(registry);
    register_delete_conditional_formatting(registry);
    register_set_dropdown_validation(registry);
    register_add_conditional_formatting(registry);
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GetConditionalFormattingArgs {
    spreadsheet_id: String,
    #[serde(default)]
    sheet_name: Option<String>,
}

fn register_get_conditional_formatting(registry: &mut ToolRegistry) {
    registry.add(
        "getConditionalFormatting",
        "Lists all conditional formatting rules for a sheet as JSON. Each rule includes its index (needed for deleteConditionalFormatting), kind (BOOLEAN or GRADIENT), ranges, condition type/values, and applied formats (colors, bold, italic).",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop(),
                "sheetName": {
                    "type": "string",
                    "description": "Name of the sheet/tab. Defaults to the first sheet if not provided."
                }
            },
            "required": ["spreadsheetId"],
            "additionalProperties": false
        }),
        |args, ctx| async move {
            let args: GetConditionalFormattingArgs = parse_args(args)?;
            let sheets = ctx.google.sheets();
            tracing::info!(
                "Getting conditional formatting rules for spreadsheet {}",
                args.spreadsheet_id
            );

            let sheet_id = sheets_helpers::resolve_sheet_id(
                &sheets,
                &args.spreadsheet_id,
                args.sheet_name.as_deref(),
            )
            .await?;

            let response = sheets
                .get(
                    &args.spreadsheet_id,
                    &[(
                        "fields",
                        "sheets(properties(sheetId,title),conditionalFormats)".to_string(),
                    )],
                )
                .await
                .map_err(|e| {
                    ToolError::user(format!(
                        "Failed to get conditional formatting: {}",
                        e.message
                    ))
                })?;

            let sheet = response
                .get("sheets")
                .and_then(|v| v.as_array())
                .and_then(|arr| {
                    arr.iter().find(|s| {
                        s.get("properties")
                            .and_then(|p| p.get("sheetId"))
                            .and_then(|v| v.as_i64())
                            == Some(sheet_id)
                    })
                });

            let sheet_title = sheet
                .and_then(|s| s.get("properties"))
                .and_then(|p| p.get("title"))
                .and_then(|v| v.as_str());

            let rules = sheet
                .and_then(|s| s.get("conditionalFormats"))
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();

            let rule_summaries: Vec<Value> = rules
                .iter()
                .enumerate()
                .map(|(idx, rule)| {
                    let boolean_rule = rule.get("booleanRule");
                    let condition = boolean_rule.and_then(|b| b.get("condition"));
                    let has_gradient = rule
                        .get("gradientRule")
                        .is_some_and(|g| !g.is_null());
                    let fmt = boolean_rule.and_then(|b| b.get("format"));

                    let ranges: Vec<String> = rule
                        .get("ranges")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .map(|r| {
                                    let start_col = r
                                        .get("startColumnIndex")
                                        .and_then(|v| v.as_i64())
                                        .map(col_index_to_letters)
                                        .unwrap_or_default();
                                    let end_col = r
                                        .get("endColumnIndex")
                                        .and_then(|v| v.as_i64())
                                        .filter(|&c| c > 0)
                                        .map(|c| col_index_to_letters(c - 1))
                                        .unwrap_or_default();
                                    let start_row = r
                                        .get("startRowIndex")
                                        .and_then(|v| v.as_i64())
                                        .map(|n| (n + 1).to_string())
                                        .unwrap_or_default();
                                    let end_row = r
                                        .get("endRowIndex")
                                        .and_then(|v| v.as_i64())
                                        .map(|n| n.to_string())
                                        .unwrap_or_default();
                                    format!("{start_col}{start_row}:{end_col}{end_row}")
                                })
                                .collect()
                        })
                        .unwrap_or_default();

                    let kind = if has_gradient { "GRADIENT" } else { "BOOLEAN" };
                    let condition_type = condition
                        .and_then(|c| c.get("type"))
                        .and_then(|v| v.as_str())
                        .or(if has_gradient { Some("GRADIENT") } else { None });
                    let condition_values: Vec<String> = condition
                        .and_then(|c| c.get("values"))
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|v| {
                                    v.get("userEnteredValue")
                                        .and_then(|u| u.as_str())
                                        .map(ToString::to_string)
                                })
                                .collect()
                        })
                        .unwrap_or_default();

                    let background_color = fmt
                        .and_then(|f| f.get("backgroundColor"))
                        .and_then(rgba_to_hex);
                    let text_format = fmt.and_then(|f| f.get("textFormat"));
                    let text_color = text_format
                        .and_then(|t| t.get("foregroundColor"))
                        .and_then(rgba_to_hex);
                    let bold = text_format
                        .and_then(|t| t.get("bold"))
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let italic = text_format
                        .and_then(|t| t.get("italic"))
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);

                    json!({
                        "index": idx,
                        "kind": kind,
                        "ranges": ranges,
                        "conditionType": condition_type,
                        "conditionValues": condition_values,
                        "backgroundColor": background_color,
                        "textColor": text_color,
                        "bold": bold,
                        "italic": italic
                    })
                })
                .collect();

            Ok(serde_json::to_string_pretty(&json!({
                "spreadsheetId": args.spreadsheet_id,
                "sheetName": sheet_title,
                "count": rule_summaries.len(),
                "rules": rule_summaries
            }))
            .unwrap_or_default())
        },
    );
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DeleteConditionalFormattingArgs {
    spreadsheet_id: String,
    #[serde(default)]
    sheet_name: Option<String>,
    rule_indices: Vec<i64>,
}

fn register_delete_conditional_formatting(registry: &mut ToolRegistry) {
    registry.add(
        "deleteConditionalFormatting",
        "Deletes one or more conditional formatting rules from a sheet by their index. Use getConditionalFormatting to list existing rules and their indices.",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop(),
                "sheetName": {
                    "type": "string",
                    "description": "Name of the sheet/tab. Defaults to the first sheet if not provided."
                },
                "ruleIndices": {
                    "type": "array",
                    "minItems": 1,
                    "items": {
                        "type": "integer",
                        "minimum": 0
                    },
                    "description": "Array of rule indices to delete (0-based, from getConditionalFormatting). Order does not matter — the tool sorts automatically."
                }
            },
            "required": ["spreadsheetId", "ruleIndices"],
            "additionalProperties": false
        }),
        |args, ctx| async move {
            let args: DeleteConditionalFormattingArgs = parse_args(args)?;
            if args.rule_indices.is_empty() {
                return Err(ToolError::user(
                    "ruleIndices must contain at least one index.",
                ));
            }
            if args.rule_indices.iter().any(|&i| i < 0) {
                return Err(ToolError::user("All ruleIndices must be non-negative."));
            }

            let sheets = ctx.google.sheets();
            tracing::info!(
                "Deleting conditional formatting rules from spreadsheet {}",
                args.spreadsheet_id
            );

            let sheet_id = sheets_helpers::resolve_sheet_id(
                &sheets,
                &args.spreadsheet_id,
                args.sheet_name.as_deref(),
            )
            .await?;

            // Sort descending to avoid index shifting during batch delete
            let mut sorted = args.rule_indices.clone();
            sorted.sort_by(|a, b| b.cmp(a));

            let requests: Vec<Value> = sorted
                .iter()
                .map(|&index| {
                    json!({
                        "deleteConditionalFormatRule": {
                            "sheetId": sheet_id,
                            "index": index
                        }
                    })
                })
                .collect();

            sheets
                .batch_update(&args.spreadsheet_id, &requests)
                .await
                .map_err(|e| {
                    ToolError::user(format!(
                        "Failed to delete conditional formatting: {}",
                        e.message
                    ))
                })?;

            let original_str = args
                .rule_indices
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            Ok(format!(
                "Successfully deleted {} conditional formatting rule(s) at indices: {original_str}.",
                sorted.len()
            ))
        },
    );
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SetDropdownValidationArgs {
    spreadsheet_id: String,
    range: String,
    #[serde(default)]
    values: Option<Vec<String>>,
    #[serde(default)]
    strict: Option<bool>,
    #[serde(default)]
    input_message: Option<String>,
}

fn register_set_dropdown_validation(registry: &mut ToolRegistry) {
    registry.add(
        "setDropdownValidation",
        "Adds or removes a dropdown list on a range of cells. Provide values to create a dropdown restricting input to those options. Omit values to remove dropdown validation from the range.",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop(),
                "range": {
                    "type": "string",
                    "description": "A1 notation range to apply the dropdown to (e.g., \"Sheet1!B2:B100\" or \"C2:C50\")."
                },
                "values": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "The allowed dropdown options (e.g., [\"Open\", \"In Progress\", \"Done\"]). Omit to remove existing dropdown validation from the range."
                },
                "strict": {
                    "type": "boolean",
                    "default": true,
                    "description": "If true, reject input that does not match one of the dropdown values."
                },
                "inputMessage": {
                    "type": "string",
                    "description": "Help text shown when a cell with the dropdown is selected."
                }
            },
            "required": ["spreadsheetId", "range"],
            "additionalProperties": false
        }),
        |args, ctx| async move {
            let args: SetDropdownValidationArgs = parse_args(args)?;
            let strict = args.strict.unwrap_or(true);
            let is_clearing = args.values.as_ref().is_none_or(|v| v.is_empty());

            let sheets = ctx.google.sheets();
            if is_clearing {
                tracing::info!(
                    "Clearing dropdown validation on \"{}\" in spreadsheet {}",
                    args.range,
                    args.spreadsheet_id
                );
            } else {
                tracing::info!(
                    "Setting dropdown validation on \"{}\" with {} options in spreadsheet {}",
                    args.range,
                    args.values.as_ref().map(|v| v.len()).unwrap_or(0),
                    args.spreadsheet_id
                );
            }

            sheets_helpers::set_dropdown_validation(
                &sheets,
                &args.spreadsheet_id,
                &args.range,
                args.values.as_deref(),
                strict,
                args.input_message.as_deref(),
            )
            .await?;

            if is_clearing {
                Ok(format!(
                    "Successfully removed dropdown validation from range \"{}\".",
                    args.range
                ))
            } else {
                let vals = args.values.unwrap_or_default();
                Ok(format!(
                    "Successfully added dropdown validation to range \"{}\" with {} options: {}.",
                    args.range,
                    vals.len(),
                    vals.join(", ")
                ))
            }
        },
    );
}

const ONE_VALUE_CONDITIONS: &[&str] = &[
    "NUMBER_GREATER",
    "NUMBER_GREATER_THAN_EQ",
    "NUMBER_LESS",
    "NUMBER_LESS_THAN_EQ",
    "NUMBER_EQ",
    "NUMBER_NOT_EQ",
    "CUSTOM_FORMULA",
];

const TWO_VALUE_CONDITIONS: &[&str] = &["NUMBER_BETWEEN", "NUMBER_NOT_BETWEEN"];

const NO_VALUE_CONDITIONS: &[&str] = &["BLANK", "NOT_BLANK"];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddConditionalFormattingArgs {
    spreadsheet_id: String,
    #[serde(default)]
    sheet_name: Option<String>,
    ranges: Vec<String>,
    condition_type: String,
    #[serde(default)]
    condition_values: Option<Vec<String>>,
    #[serde(default)]
    background_color: Option<String>,
    #[serde(default)]
    bold: Option<bool>,
    #[serde(default)]
    italic: Option<bool>,
    #[serde(default)]
    strikethrough: Option<bool>,
    #[serde(default)]
    underline: Option<bool>,
    #[serde(default)]
    foreground_color: Option<String>,
    #[serde(default)]
    font_size: Option<f64>,
}

fn register_add_conditional_formatting(registry: &mut ToolRegistry) {
    registry.add(
        "addConditionalFormatting",
        "Adds a conditional formatting rule to one or more ranges in a spreadsheet. Applies a format (background color, bold, text color, etc.) when cells meet a specified condition. Use CUSTOM_FORMULA for complex conditions like \"=$A1>$B1\". Note: each call appends a new rule — use deleteConditionalFormatting to remove existing rules before re-adding.",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop(),
                "sheetName": {
                    "type": "string",
                    "description": "Name of the sheet/tab. Defaults to the first sheet if not provided."
                },
                "ranges": {
                    "type": "array",
                    "minItems": 1,
                    "items": { "type": "string" },
                    "description": "One or more A1 notation ranges the rule applies to (e.g., [\"B2:S68\"] or [\"A1:A10\", \"C1:C10\"])."
                },
                "conditionType": {
                    "type": "string",
                    "enum": [
                        "NUMBER_GREATER",
                        "NUMBER_GREATER_THAN_EQ",
                        "NUMBER_LESS",
                        "NUMBER_LESS_THAN_EQ",
                        "NUMBER_EQ",
                        "NUMBER_NOT_EQ",
                        "CUSTOM_FORMULA",
                        "NUMBER_BETWEEN",
                        "NUMBER_NOT_BETWEEN",
                        "BLANK",
                        "NOT_BLANK"
                    ],
                    "description": "The condition type. NUMBER_* types compare cell values numerically. CUSTOM_FORMULA evaluates a formula (e.g., \"=$A1>10\"). BLANK/NOT_BLANK check whether a cell is empty."
                },
                "conditionValues": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Values for the condition. Omit or pass [] for BLANK and NOT_BLANK. Pass one value for all NUMBER_* single-operand types and CUSTOM_FORMULA. Pass two values for NUMBER_BETWEEN and NUMBER_NOT_BETWEEN (lower bound first)."
                },
                "backgroundColor": {
                    "type": "string",
                    "description": "Cell background color as hex (e.g., \"#FF9900\")."
                },
                "bold": { "type": "boolean", "description": "Apply bold text formatting." },
                "italic": { "type": "boolean", "description": "Apply italic text formatting." },
                "strikethrough": { "type": "boolean", "description": "Apply strikethrough text formatting." },
                "underline": { "type": "boolean", "description": "Apply underline text formatting." },
                "foregroundColor": {
                    "type": "string",
                    "description": "Text (foreground) color as hex (e.g., \"#FF0000\")."
                },
                "fontSize": {
                    "type": "number",
                    "minimum": 1,
                    "description": "Font size in points."
                }
            },
            "required": ["spreadsheetId", "ranges", "conditionType"]
        }),
        |args, ctx| async move {
            let args: AddConditionalFormattingArgs = parse_args(args)?;
            if args.ranges.is_empty() {
                return Err(ToolError::user("ranges must contain at least one range."));
            }
            if let Some(size) = args.font_size
                && size < 1.0
            {
                return Err(ToolError::user("fontSize must be at least 1."));
            }

            let has_format = args.background_color.is_some()
                || args.bold.is_some()
                || args.italic.is_some()
                || args.strikethrough.is_some()
                || args.underline.is_some()
                || args.foreground_color.is_some()
                || args.font_size.is_some();
            if !has_format {
                return Err(ToolError::user(
                    "At least one formatting option must be provided.",
                ));
            }

            let cond_type = args.condition_type.as_str();
            let cond_vals = args.condition_values.as_deref().unwrap_or(&[]);
            if NO_VALUE_CONDITIONS.contains(&cond_type) {
                if !cond_vals.is_empty() {
                    return Err(ToolError::user(format!(
                        "{cond_type} does not accept condition values."
                    )));
                }
            } else if TWO_VALUE_CONDITIONS.contains(&cond_type) {
                if cond_vals.len() != 2 {
                    return Err(ToolError::user(format!(
                        "{cond_type} requires exactly two condition values."
                    )));
                }
            } else if ONE_VALUE_CONDITIONS.contains(&cond_type) {
                if cond_vals.len() != 1 {
                    return Err(ToolError::user(format!(
                        "{cond_type} requires exactly one condition value."
                    )));
                }
            } else {
                return Err(ToolError::user(format!(
                    "Invalid conditionType \"{cond_type}\"."
                )));
            }

            let sheets = ctx.google.sheets();
            tracing::info!(
                "Adding conditional format rule to spreadsheet {}",
                args.spreadsheet_id
            );

            let sheet_id = sheets_helpers::resolve_sheet_id(
                &sheets,
                &args.spreadsheet_id,
                args.sheet_name.as_deref(),
            )
            .await?;

            let mut grid_ranges = Vec::with_capacity(args.ranges.len());
            for r in &args.ranges {
                grid_ranges.push(sheets_helpers::parse_a1_to_grid_range(r, sheet_id)?);
            }

            let condition_values_json: Vec<Value> = cond_vals
                .iter()
                .map(|v| json!({ "userEnteredValue": v }))
                .collect();

            let mut format = Map::new();
            if let Some(ref bg_hex) = args.background_color
                && !bg_hex.is_empty()
            {
                let rgb = sheets_helpers::hex_to_rgb(bg_hex).ok_or_else(|| {
                    ToolError::user(format!("Invalid background color: \"{bg_hex}\"."))
                })?;
                format.insert("backgroundColor".into(), json!(rgb));
            }

            let has_text_format = args.bold.is_some()
                || args.italic.is_some()
                || args.strikethrough.is_some()
                || args.underline.is_some()
                || args.font_size.is_some()
                || args.foreground_color.is_some();

            if has_text_format {
                let mut text_format = Map::new();
                if let Some(b) = args.bold {
                    text_format.insert("bold".into(), json!(b));
                }
                if let Some(i) = args.italic {
                    text_format.insert("italic".into(), json!(i));
                }
                if let Some(s) = args.strikethrough {
                    text_format.insert("strikethrough".into(), json!(s));
                }
                if let Some(u) = args.underline {
                    text_format.insert("underline".into(), json!(u));
                }
                if let Some(fs) = args.font_size {
                    text_format.insert("fontSize".into(), json!(fs));
                }
                if let Some(ref fg_hex) = args.foreground_color
                    && !fg_hex.is_empty()
                {
                    let rgb = sheets_helpers::hex_to_rgb(fg_hex).ok_or_else(|| {
                        ToolError::user(format!("Invalid foreground color: \"{fg_hex}\"."))
                    })?;
                    text_format.insert("foregroundColor".into(), json!(rgb));
                }
                format.insert("textFormat".into(), Value::Object(text_format));
            }

            sheets_helpers::add_conditional_format_rule(
                &sheets,
                &args.spreadsheet_id,
                &grid_ranges,
                cond_type,
                &condition_values_json,
                &Value::Object(format),
            )
            .await?;

            Ok(format!(
                "Successfully added conditional formatting rule to {}.",
                args.ranges.join(", ")
            ))
        },
    );
}
