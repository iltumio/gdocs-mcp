use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::error::{ToolError, ToolResult};
use crate::mcp::ToolRegistry;
use crate::sheets_helpers::{self, CellFormatInput};
use crate::types::spreadsheet_id_prop;

use super::{parse_args, rgba_to_hex, validate_non_empty};

pub fn register(registry: &mut ToolRegistry) {
    register_format_cells(registry);
    register_read_cell_format(registry);
    register_copy_formatting(registry);
    register_set_cell_borders(registry);
    register_protect_range(registry);
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NumberFormatArgs {
    #[serde(rename = "type")]
    format_type: String,
    #[serde(default)]
    pattern: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FormatCellsArgs {
    spreadsheet_id: String,
    range: String,
    #[serde(default)]
    bold: Option<bool>,
    #[serde(default)]
    italic: Option<bool>,
    #[serde(default)]
    font_size: Option<f64>,
    #[serde(default)]
    foreground_color: Option<String>,
    #[serde(default)]
    background_color: Option<String>,
    #[serde(default)]
    horizontal_alignment: Option<String>,
    #[serde(default)]
    vertical_alignment: Option<String>,
    #[serde(default)]
    wrap_strategy: Option<String>,
    #[serde(default)]
    number_format: Option<NumberFormatArgs>,
}

fn register_format_cells(registry: &mut ToolRegistry) {
    registry.add(
        "formatCells",
        "Applies formatting to a range of cells in a spreadsheet. Supports bold, italic, font size, text color, background color, alignment, and number format. Use range '1:1' to format an entire header row, 'A:A' for an entire column, or 'A1:D1' for specific cells. Use numberFormat to control how values are displayed (e.g. as numbers, text, dates) or to clear a format by setting type to 'TEXT'.",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop(),
                "range": {
                    "type": "string",
                    "description": "A1 notation range to format. Examples: \"Sheet1!A1:D1\", \"1:1\" (entire row 1), \"A:A\" (entire column A), \"B2:E10\"."
                },
                "bold": { "type": "boolean", "description": "Apply bold text formatting." },
                "italic": { "type": "boolean", "description": "Apply italic text formatting." },
                "fontSize": { "type": "number", "minimum": 1, "description": "Font size in points." },
                "foregroundColor": { "type": "string", "description": "Text color as hex (e.g., \"#FF0000\")." },
                "backgroundColor": { "type": "string", "description": "Cell background color as hex (e.g., \"#D9EAD3\")." },
                "horizontalAlignment": {
                    "type": "string",
                    "enum": ["LEFT", "CENTER", "RIGHT"],
                    "description": "Horizontal text alignment."
                },
                "verticalAlignment": {
                    "type": "string",
                    "enum": ["TOP", "MIDDLE", "BOTTOM"],
                    "description": "Vertical text alignment within the cell."
                },
                "wrapStrategy": {
                    "type": "string",
                    "enum": ["OVERFLOW_CELL", "CLIP", "WRAP"],
                    "description": "Text wrap strategy: WRAP wraps to multiple lines, CLIP truncates, OVERFLOW_CELL overflows into adjacent cells."
                },
                "numberFormat": {
                    "type": "object",
                    "properties": {
                        "type": {
                            "type": "string",
                            "enum": ["TEXT", "NUMBER", "PERCENT", "CURRENCY", "DATE", "TIME", "DATE_TIME", "SCIENTIFIC"],
                            "description": "Number format type. Use \"TEXT\" to treat cells as plain text (also clears any existing date/number format). Use \"NUMBER\" for general numeric display."
                        },
                        "pattern": {
                            "type": "string",
                            "description": "Optional custom format pattern (e.g., \"0.00\", \"#,##0\", \"yyyy-MM-dd\"). If omitted, the default pattern for the type is used."
                        }
                    },
                    "required": ["type"],
                    "description": "Controls how cell values are displayed. Useful for clearing date formatting (set type to \"TEXT\") or applying a custom number pattern."
                }
            },
            "required": ["spreadsheetId", "range"]
        }),
        |args, ctx| async move {
            let args: FormatCellsArgs = parse_args(args)?;
            let has_any = args.bold.is_some()
                || args.italic.is_some()
                || args.font_size.is_some()
                || args.foreground_color.is_some()
                || args.background_color.is_some()
                || args.horizontal_alignment.is_some()
                || args.vertical_alignment.is_some()
                || args.wrap_strategy.is_some()
                || args.number_format.is_some();
            if !has_any {
                return Err(ToolError::user(
                    "At least one formatting option must be provided.",
                ));
            }
            if let Some(size) = args.font_size
                && size < 1.0
            {
                return Err(ToolError::user("fontSize must be at least 1."));
            }
            if let Some(ref ha) = args.horizontal_alignment
                && !matches!(ha.as_str(), "LEFT" | "CENTER" | "RIGHT")
            {
                return Err(ToolError::user(format!("Invalid horizontalAlignment \"{ha}\".")));
            }
            if let Some(ref va) = args.vertical_alignment
                && !matches!(va.as_str(), "TOP" | "MIDDLE" | "BOTTOM")
            {
                return Err(ToolError::user(format!("Invalid verticalAlignment \"{va}\".")));
            }
            if let Some(ref ws) = args.wrap_strategy
                && !matches!(ws.as_str(), "OVERFLOW_CELL" | "CLIP" | "WRAP")
            {
                return Err(ToolError::user(format!("Invalid wrapStrategy \"{ws}\".")));
            }
            if let Some(ref nf) = args.number_format
                && !matches!(
                    nf.format_type.as_str(),
                    "TEXT"
                        | "NUMBER"
                        | "PERCENT"
                        | "CURRENCY"
                        | "DATE"
                        | "TIME"
                        | "DATE_TIME"
                        | "SCIENTIFIC"
                )
            {
                return Err(ToolError::user(format!(
                    "Invalid numberFormat type \"{}\".",
                    nf.format_type
                )));
            }

            let background_color = match args.background_color.as_deref() {
                Some(hex) if !hex.is_empty() => {
                    let rgb = sheets_helpers::hex_to_rgb(hex).ok_or_else(|| {
                        ToolError::user(format!("Invalid background color: \"{hex}\"."))
                    })?;
                    Some(rgb)
                }
                _ => None,
            };

            let foreground_color = match args.foreground_color.as_deref() {
                Some(hex) if !hex.is_empty() => {
                    let rgb = sheets_helpers::hex_to_rgb(hex).ok_or_else(|| {
                        ToolError::user(format!("Invalid foreground color: \"{hex}\"."))
                    })?;
                    Some(rgb)
                }
                _ => None,
            };

            let fmt = CellFormatInput {
                background_color,
                foreground_color,
                font_size: args.font_size,
                bold: args.bold,
                italic: args.italic,
                horizontal_alignment: args.horizontal_alignment,
                vertical_alignment: args.vertical_alignment,
                wrap_strategy: args.wrap_strategy,
                number_format: args.number_format.map(|nf| (nf.format_type, nf.pattern)),
            };

            let sheets = ctx.google.sheets();
            tracing::info!(
                "Formatting cells in range \"{}\" of spreadsheet {}",
                args.range,
                args.spreadsheet_id
            );

            sheets_helpers::format_cells(&sheets, &args.spreadsheet_id, &args.range, &fmt).await?;
            Ok(format!(
                "Successfully applied formatting to range \"{}\".",
                args.range
            ))
        },
    );
}

fn simplify_format(fmt: &Value) -> Option<Value> {
    if fmt.is_null() || !fmt.is_object() {
        return None;
    }
    let mut result = Map::new();

    if let Some(tf_raw) = fmt.get("textFormat")
        && tf_raw.is_object()
    {
        let mut tf = Map::new();
        if tf_raw.get("bold").and_then(|v| v.as_bool()) == Some(true) {
            tf.insert("bold".into(), json!(true));
        }
        if tf_raw.get("italic").and_then(|v| v.as_bool()) == Some(true) {
            tf.insert("italic".into(), json!(true));
        }
        if tf_raw.get("strikethrough").and_then(|v| v.as_bool()) == Some(true) {
            tf.insert("strikethrough".into(), json!(true));
        }
        if tf_raw.get("underline").and_then(|v| v.as_bool()) == Some(true) {
            tf.insert("underline".into(), json!(true));
        }
        if let Some(fs) = tf_raw.get("fontSize")
            && !fs.is_null()
        {
            tf.insert("fontSize".into(), fs.clone());
        }
        if let Some(ff) = tf_raw.get("fontFamily").and_then(|v| v.as_str())
            && !ff.is_empty()
        {
            tf.insert("fontFamily".into(), json!(ff));
        }
        if let Some(rgb) = tf_raw
            .get("foregroundColorStyle")
            .and_then(|s| s.get("rgbColor"))
            .and_then(rgba_to_hex)
            .or_else(|| tf_raw.get("foregroundColor").and_then(rgba_to_hex))
        {
            tf.insert("foregroundColor".into(), json!(rgb));
        }
        if !tf.is_empty() {
            result.insert("textFormat".into(), Value::Object(tf));
        }
    }

    if let Some(bg) = fmt
        .get("backgroundColorStyle")
        .and_then(|s| s.get("rgbColor"))
        .and_then(rgba_to_hex)
        .or_else(|| fmt.get("backgroundColor").and_then(rgba_to_hex))
    {
        result.insert("backgroundColor".into(), json!(bg));
    }

    if let Some(ha) = fmt.get("horizontalAlignment").and_then(|v| v.as_str())
        && !ha.is_empty()
    {
        result.insert("horizontalAlignment".into(), json!(ha));
    }
    if let Some(va) = fmt.get("verticalAlignment").and_then(|v| v.as_str())
        && !va.is_empty()
    {
        result.insert("verticalAlignment".into(), json!(va));
    }

    if let Some(nf) = fmt.get("numberFormat")
        && nf.is_object()
    {
        let mut nf_out = Map::new();
        if let Some(t) = nf.get("type") {
            nf_out.insert("type".into(), t.clone());
        }
        if let Some(p) = nf.get("pattern") {
            nf_out.insert("pattern".into(), p.clone());
        }
        result.insert("numberFormat".into(), Value::Object(nf_out));
    }

    if let Some(borders_raw) = fmt.get("borders")
        && borders_raw.is_object()
    {
        let mut borders = Map::new();
        for side in ["top", "bottom", "left", "right"] {
            if let Some(b) = borders_raw.get(side)
                && b.is_object()
            {
                let mut side_obj = Map::new();
                if let Some(style) = b.get("style") {
                    side_obj.insert("style".into(), style.clone());
                }
                if let Some(col) = b
                    .get("colorStyle")
                    .and_then(|s| s.get("rgbColor"))
                    .and_then(rgba_to_hex)
                    .or_else(|| b.get("color").and_then(rgba_to_hex))
                {
                    side_obj.insert("color".into(), json!(col));
                }
                borders.insert(side.into(), Value::Object(side_obj));
            }
        }
        if !borders.is_empty() {
            result.insert("borders".into(), Value::Object(borders));
        }
    }

    if let Some(ws) = fmt.get("wrapStrategy").and_then(|v| v.as_str())
        && !ws.is_empty()
    {
        result.insert("wrapStrategy".into(), json!(ws));
    }

    if result.is_empty() {
        None
    } else {
        Some(Value::Object(result))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReadCellFormatArgs {
    spreadsheet_id: String,
    range: String,
}

fn register_read_cell_format(registry: &mut ToolRegistry) {
    registry.add(
        "readCellFormat",
        "Reads the formatting/style of cells in a given range. Returns formatting details like bold, italic, fontSize, fontFamily, colors, alignment, borders, and number format per cell.",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop(),
                "range": {
                    "type": "string",
                    "description": "A1 notation range to read formatting from (e.g., \"Sheet1!A1:D5\" or \"A1:B2\")."
                }
            },
            "required": ["spreadsheetId", "range"],
            "additionalProperties": false
        }),
        |args, ctx| async move {
            let args: ReadCellFormatArgs = parse_args(args)?;
            let sheets = ctx.google.sheets();
            tracing::info!(
                "Reading cell format for range \"{}\" in spreadsheet {}",
                args.range,
                args.spreadsheet_id
            );

            let response = sheets
                .get(
                    &args.spreadsheet_id,
                    &[
                        ("ranges", args.range.clone()),
                        ("includeGridData", "true".to_string()),
                        (
                            "fields",
                            "sheets.data.rowData.values.userEnteredFormat,sheets.data.startRow,sheets.data.startColumn"
                                .to_string(),
                        ),
                    ],
                )
                .await
                .map_err(|e| ToolError::user(format!("Failed to read cell format: {}", e.message)))?;

            let sheet_data = response
                .get("sheets")
                .and_then(|s| s.get(0))
                .and_then(|s| s.get("data"))
                .and_then(|d| d.get(0));

            let Some(row_data) = sheet_data
                .and_then(|d| d.get("rowData"))
                .and_then(|r| r.as_array())
            else {
                return Ok(serde_json::to_string_pretty(&json!({
                    "range": args.range,
                    "cells": []
                }))
                .unwrap_or_default());
            };

            let start_row = sheet_data
                .and_then(|d| d.get("startRow"))
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let start_col = sheet_data
                .and_then(|d| d.get("startColumn"))
                .and_then(|v| v.as_i64())
                .unwrap_or(0);

            let mut cells = Vec::new();
            for (row_idx, row) in row_data.iter().enumerate() {
                let Some(values) = row.get("values").and_then(|v| v.as_array()) else {
                    continue;
                };
                for (col_idx, cell_data) in values.iter().enumerate() {
                    if let Some(uef) = cell_data.get("userEnteredFormat")
                        && let Some(fmt) = simplify_format(uef)
                    {
                        let cell_ref = sheets_helpers::row_col_to_a1(
                            start_row + row_idx as i64,
                            start_col + col_idx as i64,
                        )?;
                        cells.push(json!({ "cell": cell_ref, "format": fmt }));
                    }
                }
            }

            Ok(serde_json::to_string_pretty(&json!({
                "range": args.range,
                "cells": cells
            }))
            .unwrap_or_default())
        },
    );
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CopyFormattingArgs {
    spreadsheet_id: String,
    source_sheet_name: String,
    source_range: String,
    destination_sheet_name: String,
    destination_range: String,
}

fn register_copy_formatting(registry: &mut ToolRegistry) {
    registry.add(
        "copyFormatting",
        "Copies formatting (not values) from a source range to a destination range within the same spreadsheet. Copies bold, colors, borders, number formats, etc.",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop(),
                "sourceSheetName": {
                    "type": "string",
                    "minLength": 1,
                    "description": "Source sheet/tab name (e.g., \"Sheet1\")."
                },
                "sourceRange": {
                    "type": "string",
                    "description": "A1 notation for the source range (e.g., \"A1:D10\"). Do not include the sheet name — use sourceSheetName instead."
                },
                "destinationSheetName": {
                    "type": "string",
                    "minLength": 1,
                    "description": "Destination sheet/tab name (e.g., \"Sheet2\")."
                },
                "destinationRange": {
                    "type": "string",
                    "description": "A1 notation for the destination range (e.g., \"A1:D10\"). Do not include the sheet name — use destinationSheetName instead."
                }
            },
            "required": [
                "spreadsheetId",
                "sourceSheetName",
                "sourceRange",
                "destinationSheetName",
                "destinationRange"
            ],
            "additionalProperties": false
        }),
        |args, ctx| async move {
            let args: CopyFormattingArgs = parse_args(args)?;
            validate_non_empty(&args.source_sheet_name, "sourceSheetName")?;
            validate_non_empty(&args.destination_sheet_name, "destinationSheetName")?;

            let sheets = ctx.google.sheets();
            tracing::info!(
                "Copying formatting from {}!{} to {}!{} in spreadsheet {}",
                args.source_sheet_name,
                args.source_range,
                args.destination_sheet_name,
                args.destination_range,
                args.spreadsheet_id
            );

            let source_sheet_id = sheets_helpers::resolve_sheet_id(
                &sheets,
                &args.spreadsheet_id,
                Some(&args.source_sheet_name),
            )
            .await?;
            let dest_sheet_id = sheets_helpers::resolve_sheet_id(
                &sheets,
                &args.spreadsheet_id,
                Some(&args.destination_sheet_name),
            )
            .await?;

            let source_grid =
                sheets_helpers::parse_a1_to_grid_range(&args.source_range, source_sheet_id)?;
            let dest_grid =
                sheets_helpers::parse_a1_to_grid_range(&args.destination_range, dest_sheet_id)?;

            sheets
                .batch_update(
                    &args.spreadsheet_id,
                    &[json!({
                        "copyPaste": {
                            "source": source_grid,
                            "destination": dest_grid,
                            "pasteType": "PASTE_FORMAT"
                        }
                    })],
                )
                .await
                .map_err(|e| {
                    ToolError::user(format!("Failed to copy formatting: {}", e.message))
                })?;

            Ok(format!(
                "Successfully copied formatting from {}!{} to {}!{}.",
                args.source_sheet_name,
                args.source_range,
                args.destination_sheet_name,
                args.destination_range
            ))
        },
    );
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BorderSpec {
    style: String,
    #[serde(default)]
    color: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetCellBordersArgs {
    spreadsheet_id: String,
    range: String,
    #[serde(default)]
    top: Option<BorderSpec>,
    #[serde(default)]
    bottom: Option<BorderSpec>,
    #[serde(default)]
    left: Option<BorderSpec>,
    #[serde(default)]
    right: Option<BorderSpec>,
    #[serde(default)]
    inner_horizontal: Option<BorderSpec>,
    #[serde(default)]
    inner_vertical: Option<BorderSpec>,
}

fn border_side_schema(description: &str) -> Value {
    json!({
        "type": "object",
        "description": description,
        "properties": {
            "style": {
                "type": "string",
                "enum": ["SOLID", "SOLID_MEDIUM", "SOLID_THICK", "DOTTED", "DASHED", "DOUBLE", "NONE"],
                "description": "Border line style."
            },
            "color": {
                "type": "string",
                "description": "Border color as hex (e.g., \"#000000\"). Defaults to black."
            }
        },
        "required": ["style"]
    })
}

fn build_border_value(spec: &BorderSpec) -> ToolResult<Value> {
    if !matches!(
        spec.style.as_str(),
        "SOLID" | "SOLID_MEDIUM" | "SOLID_THICK" | "DOTTED" | "DASHED" | "DOUBLE" | "NONE"
    ) {
        return Err(ToolError::user(format!(
            "Invalid border style: \"{}\".",
            spec.style
        )));
    }
    let mut border = json!({ "style": spec.style });
    if let Some(ref hex) = spec.color
        && !hex.is_empty()
    {
        let rgb = sheets_helpers::hex_to_rgb(hex)
            .ok_or_else(|| ToolError::user(format!("Invalid border color: \"{hex}\".")))?;
        border["colorStyle"] = json!({ "rgbColor": rgb });
    }
    Ok(border)
}

fn register_set_cell_borders(registry: &mut ToolRegistry) {
    registry.add(
        "setCellBorders",
        "Sets borders on a range of cells. Each side (top, bottom, left, right, innerHorizontal, innerVertical) can be configured independently with a style and color. Use style \"NONE\" to remove a border.",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop(),
                "range": {
                    "type": "string",
                    "description": "A1 notation range (e.g., \"Sheet1!A1:D10\", \"1:1\", \"A:A\")."
                },
                "top": border_side_schema("Top border of the range."),
                "bottom": border_side_schema("Bottom border of the range."),
                "left": border_side_schema("Left border of the range."),
                "right": border_side_schema("Right border of the range."),
                "innerHorizontal": border_side_schema("Horizontal borders between rows inside the range."),
                "innerVertical": border_side_schema("Vertical borders between columns inside the range.")
            },
            "required": ["spreadsheetId", "range"]
        }),
        |args, ctx| async move {
            let args: SetCellBordersArgs = parse_args(args)?;
            if args.top.is_none()
                && args.bottom.is_none()
                && args.left.is_none()
                && args.right.is_none()
                && args.inner_horizontal.is_none()
                && args.inner_vertical.is_none()
            {
                return Err(ToolError::user(
                    "At least one border side must be specified.",
                ));
            }

            let sheets = ctx.google.sheets();
            tracing::info!(
                "Setting borders on range \"{}\" in spreadsheet {}",
                args.range,
                args.spreadsheet_id
            );

            let (sheet_name, a1_range) = sheets_helpers::parse_range(&args.range);
            let sheet_id = sheets_helpers::resolve_sheet_id(
                &sheets,
                &args.spreadsheet_id,
                sheet_name.as_deref(),
            )
            .await?;
            let grid_range = sheets_helpers::parse_a1_to_grid_range(&a1_range, sheet_id)?;

            let mut update_borders = Map::new();
            update_borders.insert("range".into(), grid_range);
            if let Some(ref b) = args.top {
                update_borders.insert("top".into(), build_border_value(b)?);
            }
            if let Some(ref b) = args.bottom {
                update_borders.insert("bottom".into(), build_border_value(b)?);
            }
            if let Some(ref b) = args.left {
                update_borders.insert("left".into(), build_border_value(b)?);
            }
            if let Some(ref b) = args.right {
                update_borders.insert("right".into(), build_border_value(b)?);
            }
            if let Some(ref b) = args.inner_horizontal {
                update_borders.insert("innerHorizontal".into(), build_border_value(b)?);
            }
            if let Some(ref b) = args.inner_vertical {
                update_borders.insert("innerVertical".into(), build_border_value(b)?);
            }

            sheets
                .batch_update(
                    &args.spreadsheet_id,
                    &[json!({ "updateBorders": Value::Object(update_borders) })],
                )
                .await
                .map_err(|e| ToolError::user(format!("Failed to set borders: {}", e.message)))?;

            Ok(format!("Successfully set borders on range \"{}\".", args.range))
        },
    );
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProtectRangeArgs {
    spreadsheet_id: String,
    #[serde(default)]
    sheet_name: Option<String>,
    #[serde(default)]
    range: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    warning_only: Option<bool>,
}

fn register_protect_range(registry: &mut ToolRegistry) {
    registry.add(
        "protectRange",
        "Locks (protects) a range or an entire sheet to prevent accidental edits. Optionally specify a description. The protection applies to the authenticated user's account.",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop(),
                "sheetName": {
                    "type": "string",
                    "description": "Name of the sheet/tab. Defaults to the first sheet if not provided."
                },
                "range": {
                    "type": "string",
                    "description": "A1 notation range to protect (e.g., \"A1:D10\", \"1:1\"). Omit to protect the entire sheet."
                },
                "description": {
                    "type": "string",
                    "description": "Human-readable description for this protection (e.g., \"Header row — do not edit\")."
                },
                "warningOnly": {
                    "type": "boolean",
                    "description": "If true, shows a warning when editing but does not block it. Defaults to false (fully locked)."
                }
            },
            "required": ["spreadsheetId"],
            "additionalProperties": false
        }),
        |args, ctx| async move {
            let args: ProtectRangeArgs = parse_args(args)?;
            let sheets = ctx.google.sheets();
            tracing::info!("Protecting range in spreadsheet {}", args.spreadsheet_id);

            let sheet_id = sheets_helpers::resolve_sheet_id(
                &sheets,
                &args.spreadsheet_id,
                args.sheet_name.as_deref(),
            )
            .await?;

            let grid_range = match args.range.as_deref() {
                Some(r) if !r.is_empty() => sheets_helpers::parse_a1_to_grid_range(r, sheet_id)?,
                _ => json!({ "sheetId": sheet_id }),
            };

            let warning_only = args.warning_only.unwrap_or(false);
            let protected_range = json!({
                "description": args.description.as_deref().unwrap_or(""),
                "warningOnly": warning_only,
                "range": grid_range
            });

            let response = sheets
                .batch_update(
                    &args.spreadsheet_id,
                    &[json!({
                        "addProtectedRange": {
                            "protectedRange": protected_range
                        }
                    })],
                )
                .await
                .map_err(|e| ToolError::user(format!("Failed to protect range: {}", e.message)))?;

            let prot_id = response
                .get("replies")
                .and_then(|r| r.get(0))
                .and_then(|r| r.get("addProtectedRange"))
                .and_then(|a| a.get("protectedRange"))
                .and_then(|p| p.get("protectedRangeId"))
                .and_then(|v| v.as_i64())
                .map(|n| n.to_string())
                .unwrap_or_else(|| "undefined".to_string());

            let target = match args.range.as_deref() {
                Some(r) if !r.is_empty() => format!("range \"{r}\""),
                _ => "entire sheet".to_string(),
            };
            let mode = if warning_only {
                "warning-only"
            } else {
                "fully locked"
            };
            Ok(format!(
                "Successfully protected {target} (Protection ID: {prot_id}, mode: {mode})."
            ))
        },
    );
}
