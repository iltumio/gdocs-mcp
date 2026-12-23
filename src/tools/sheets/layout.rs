use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::ToolError;
use crate::mcp::ToolRegistry;
use crate::sheets_helpers;
use crate::types::spreadsheet_id_prop;

use super::parse_args;

pub fn register(registry: &mut ToolRegistry) {
    register_freeze_rows_and_columns(registry);
    register_set_column_widths(registry);
    register_auto_resize_columns(registry);
    register_auto_resize_rows(registry);
    register_set_row_heights(registry);
    register_group_rows(registry);
    register_ungroup_all_rows(registry);
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FreezeRowsAndColumnsArgs {
    spreadsheet_id: String,
    #[serde(default)]
    sheet_name: Option<String>,
    #[serde(default)]
    frozen_rows: Option<i64>,
    #[serde(default)]
    frozen_columns: Option<i64>,
}

fn register_freeze_rows_and_columns(registry: &mut ToolRegistry) {
    registry.add(
        "freezeRowsAndColumns",
        "Pins rows and/or columns so they stay visible when scrolling. Use frozenRows=1 to freeze a header row. Set a value to 0 to unfreeze.",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop(),
                "sheetName": {
                    "type": "string",
                    "description": "Name of the sheet/tab. Defaults to the first sheet if not provided."
                },
                "frozenRows": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Number of rows to freeze from the top (e.g., 1 for a header row). Set to 0 to unfreeze rows."
                },
                "frozenColumns": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Number of columns to freeze from the left. Set to 0 to unfreeze columns."
                }
            },
            "required": ["spreadsheetId"]
        }),
        |args, ctx| async move {
            let args: FreezeRowsAndColumnsArgs = parse_args(args)?;
            if args.frozen_rows.is_none() && args.frozen_columns.is_none() {
                return Err(ToolError::user(
                    "At least one of frozenRows or frozenColumns must be provided.",
                ));
            }
            if let Some(r) = args.frozen_rows
                && r < 0
            {
                return Err(ToolError::user("frozenRows must be at least 0."));
            }
            if let Some(c) = args.frozen_columns
                && c < 0
            {
                return Err(ToolError::user("frozenColumns must be at least 0."));
            }

            let sheets = ctx.google.sheets();
            tracing::info!(
                "Freezing rows={:?}, cols={:?} in spreadsheet {}",
                args.frozen_rows,
                args.frozen_columns,
                args.spreadsheet_id
            );

            sheets_helpers::freeze_rows_and_columns(
                &sheets,
                &args.spreadsheet_id,
                args.sheet_name.as_deref(),
                args.frozen_rows,
                args.frozen_columns,
            )
            .await?;

            let mut parts = Vec::new();
            if let Some(r) = args.frozen_rows {
                if r == 0 {
                    parts.push("unfroze rows".to_string());
                } else {
                    parts.push(format!("froze top {r} row(s)"));
                }
            }
            if let Some(c) = args.frozen_columns {
                if c == 0 {
                    parts.push("unfroze columns".to_string());
                } else {
                    parts.push(format!("froze left {c} column(s)"));
                }
            }

            Ok(format!("Successfully {}.", parts.join(" and ")))
        },
    );
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ColumnWidthSpec {
    column: String,
    width: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SetColumnWidthsArgs {
    spreadsheet_id: String,
    #[serde(default)]
    sheet_name: Option<String>,
    column_widths: Vec<ColumnWidthSpec>,
}

fn register_set_column_widths(registry: &mut ToolRegistry) {
    registry.add(
        "setColumnWidths",
        "Sets the width (in pixels) of one or more columns in a spreadsheet. Accepts multiple column specs in a single call, each targeting a single column or a contiguous range (e.g., \"A\", \"B:D\").",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop(),
                "sheetName": {
                    "type": "string",
                    "description": "Name of the sheet/tab. Defaults to the first sheet if not provided."
                },
                "columnWidths": {
                    "type": "array",
                    "minItems": 1,
                    "items": {
                        "type": "object",
                        "properties": {
                            "column": {
                                "type": "string",
                                "description": "Column or column range in A1 notation (e.g., \"A\", \"B:D\")."
                            },
                            "width": {
                                "type": "integer",
                                "minimum": 0,
                                "description": "Width in pixels. Use 0 to hide the column."
                            }
                        },
                        "required": ["column", "width"],
                        "additionalProperties": false
                    },
                    "description": "List of column width specifications to apply."
                }
            },
            "required": ["spreadsheetId", "columnWidths"],
            "additionalProperties": false
        }),
        |args, ctx| async move {
            let args: SetColumnWidthsArgs = parse_args(args)?;
            if args.column_widths.is_empty() {
                return Err(ToolError::user(
                    "columnWidths must contain at least one specification.",
                ));
            }
            for cw in &args.column_widths {
                if cw.width < 0 {
                    return Err(ToolError::user("Column width must be at least 0."));
                }
            }

            let sheets = ctx.google.sheets();
            tracing::info!("Setting column widths in spreadsheet {}", args.spreadsheet_id);

            let specs: Vec<(String, i64)> = args
                .column_widths
                .iter()
                .map(|cw| (cw.column.clone(), cw.width))
                .collect();

            sheets_helpers::set_column_widths(
                &sheets,
                &args.spreadsheet_id,
                args.sheet_name.as_deref(),
                &specs,
            )
            .await?;

            let summary = args
                .column_widths
                .iter()
                .map(|cw| format!("{}={}px", cw.column, cw.width))
                .collect::<Vec<_>>()
                .join(", ");

            Ok(format!("Successfully set column widths: {summary}."))
        },
    );
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AutoResizeColumnsArgs {
    spreadsheet_id: String,
    #[serde(default)]
    sheet_name: Option<String>,
    #[serde(default)]
    columns: Option<String>,
}

fn register_auto_resize_columns(registry: &mut ToolRegistry) {
    registry.add(
        "autoResizeColumns",
        "Auto-resizes columns in a spreadsheet to fit their content. Optionally restrict to a column range (e.g., \"A:S\"); defaults to all columns.",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop(),
                "sheetName": {
                    "type": "string",
                    "description": "Name of the sheet/tab. Defaults to the first sheet if not provided."
                },
                "columns": {
                    "type": "string",
                    "description": "Column range to resize in A1 notation (e.g., \"A:S\"). Omit to resize all columns."
                }
            },
            "required": ["spreadsheetId"],
            "additionalProperties": false
        }),
        |args, ctx| async move {
            let args: AutoResizeColumnsArgs = parse_args(args)?;
            let sheets = ctx.google.sheets();
            tracing::info!(
                "Auto-resizing columns in spreadsheet {}",
                args.spreadsheet_id
            );

            let sheet_id = sheets_helpers::resolve_sheet_id(
                &sheets,
                &args.spreadsheet_id,
                args.sheet_name.as_deref(),
            )
            .await?;

            let mut dimension_range = json!({
                "sheetId": sheet_id,
                "dimension": "COLUMNS"
            });

            if let Some(ref cols) = args.columns
                && !cols.is_empty()
            {
                if let Some(colon_idx) = cols.find(':') {
                    let start = sheets_helpers::col_letters_to_index(cols[..colon_idx].trim());
                    let end = sheets_helpers::col_letters_to_index(cols[colon_idx + 1..].trim()) + 1;
                    dimension_range["startIndex"] = json!(start);
                    dimension_range["endIndex"] = json!(end);
                } else {
                    let idx = sheets_helpers::col_letters_to_index(cols.trim());
                    dimension_range["startIndex"] = json!(idx);
                    dimension_range["endIndex"] = json!(idx + 1);
                }
            }

            sheets
                .batch_update(
                    &args.spreadsheet_id,
                    &[json!({
                        "autoResizeDimensions": {
                            "dimensions": dimension_range
                        }
                    })],
                )
                .await
                .map_err(|e| {
                    ToolError::user(format!("Failed to auto-resize columns: {}", e.message))
                })?;

            let range_desc = match args.columns.as_deref() {
                Some(c) if !c.is_empty() => format!("columns {c}"),
                _ => "all columns".to_string(),
            };
            Ok(format!(
                "Successfully auto-resized {range_desc} to fit content."
            ))
        },
    );
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AutoResizeRowsArgs {
    spreadsheet_id: String,
    #[serde(default)]
    sheet_name: Option<String>,
    #[serde(default)]
    start_row: Option<i64>,
    #[serde(default)]
    end_row: Option<i64>,
}

fn register_auto_resize_rows(registry: &mut ToolRegistry) {
    registry.add(
        "autoResizeRows",
        "Auto-resizes rows in a spreadsheet to fit their content. Optionally restrict to a row range (e.g., startRow=2, endRow=50); defaults to all rows.",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop(),
                "sheetName": {
                    "type": "string",
                    "description": "Name of the sheet/tab. Defaults to the first sheet if not provided."
                },
                "startRow": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "1-based start row index (inclusive). Omit to start from row 1."
                },
                "endRow": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "1-based end row index (inclusive). Omit to resize to the last row."
                }
            },
            "required": ["spreadsheetId"]
        }),
        |args, ctx| async move {
            let args: AutoResizeRowsArgs = parse_args(args)?;
            if let Some(sr) = args.start_row
                && sr < 1
            {
                return Err(ToolError::user("startRow must be at least 1."));
            }
            if let Some(er) = args.end_row
                && er < 1
            {
                return Err(ToolError::user("endRow must be at least 1."));
            }
            if let (Some(sr), Some(er)) = (args.start_row, args.end_row)
                && er < sr
            {
                return Err(ToolError::user(
                    "endRow must be greater than or equal to startRow.",
                ));
            }

            let sheets = ctx.google.sheets();
            tracing::info!("Auto-resizing rows in spreadsheet {}", args.spreadsheet_id);

            let sheet_id = sheets_helpers::resolve_sheet_id(
                &sheets,
                &args.spreadsheet_id,
                args.sheet_name.as_deref(),
            )
            .await?;

            let mut dimension_range = json!({
                "sheetId": sheet_id,
                "dimension": "ROWS"
            });
            if let Some(sr) = args.start_row {
                dimension_range["startIndex"] = json!(sr - 1);
            }
            if let Some(er) = args.end_row {
                dimension_range["endIndex"] = json!(er);
            }

            sheets
                .batch_update(
                    &args.spreadsheet_id,
                    &[json!({
                        "autoResizeDimensions": {
                            "dimensions": dimension_range
                        }
                    })],
                )
                .await
                .map_err(|e| {
                    ToolError::user(format!("Failed to auto-resize rows: {}", e.message))
                })?;

            let range_desc = match args.start_row {
                Some(sr) => {
                    let end_str = args
                        .end_row
                        .map(|e| e.to_string())
                        .unwrap_or_else(|| "end".to_string());
                    format!("rows {sr}–{end_str}")
                }
                None => "all rows".to_string(),
            };
            Ok(format!(
                "Successfully auto-resized {range_desc} to fit content."
            ))
        },
    );
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetRowHeightsArgs {
    spreadsheet_id: String,
    #[serde(default)]
    sheet_name: Option<String>,
    start_row: i64,
    end_row: i64,
    pixel_size: i64,
}

fn register_set_row_heights(registry: &mut ToolRegistry) {
    registry.add(
        "setRowHeights",
        "Sets a fixed pixel height for a range of rows in a spreadsheet. Useful for ensuring rows are tall enough to display wrapped text.",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop(),
                "sheetName": {
                    "type": "string",
                    "description": "Name of the sheet/tab. Defaults to the first sheet if not provided."
                },
                "startRow": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "1-based start row index (inclusive)."
                },
                "endRow": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "1-based end row index (inclusive)."
                },
                "pixelSize": {
                    "type": "integer",
                    "minimum": 2,
                    "description": "Height in pixels (e.g., 40 for comfortable single-line, 80 for two-line wrapped text)."
                }
            },
            "required": ["spreadsheetId", "startRow", "endRow", "pixelSize"]
        }),
        |args, ctx| async move {
            let args: SetRowHeightsArgs = parse_args(args)?;
            if args.start_row < 1 || args.end_row < 1 {
                return Err(ToolError::user("startRow and endRow must be at least 1."));
            }
            if args.end_row < args.start_row {
                return Err(ToolError::user(
                    "endRow must be greater than or equal to startRow.",
                ));
            }
            if args.pixel_size < 2 {
                return Err(ToolError::user("pixelSize must be at least 2."));
            }

            let sheets = ctx.google.sheets();
            tracing::info!("Setting row heights in spreadsheet {}", args.spreadsheet_id);

            let sheet_id = sheets_helpers::resolve_sheet_id(
                &sheets,
                &args.spreadsheet_id,
                args.sheet_name.as_deref(),
            )
            .await?;

            sheets
                .batch_update(
                    &args.spreadsheet_id,
                    &[json!({
                        "updateDimensionProperties": {
                            "range": {
                                "sheetId": sheet_id,
                                "dimension": "ROWS",
                                "startIndex": args.start_row - 1,
                                "endIndex": args.end_row
                            },
                            "properties": { "pixelSize": args.pixel_size },
                            "fields": "pixelSize"
                        }
                    })],
                )
                .await
                .map_err(|e| {
                    ToolError::user(format!("Failed to set row heights: {}", e.message))
                })?;

            Ok(format!(
                "Successfully set rows {}–{} to {}px height.",
                args.start_row, args.end_row, args.pixel_size
            ))
        },
    );
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RowGroupRange {
    start_row_index: i64,
    end_row_index: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GroupRowsArgs {
    spreadsheet_id: String,
    #[serde(default)]
    sheet_name: Option<String>,
    groups: Vec<RowGroupRange>,
}

fn register_group_rows(registry: &mut ToolRegistry) {
    registry.add(
        "groupRows",
        "Creates collapsible row groups in a Google Sheet using the Sheets API addDimensionGroup request. Each group specifies a range of rows (1-based, inclusive) to collapse.",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop(),
                "sheetName": {
                    "type": "string",
                    "description": "Name of the sheet/tab. Defaults to the first sheet if not provided."
                },
                "groups": {
                    "type": "array",
                    "minItems": 1,
                    "items": {
                        "type": "object",
                        "properties": {
                            "startRowIndex": {
                                "type": "integer",
                                "description": "1-based row number of the first row in the group (inclusive)."
                            },
                            "endRowIndex": {
                                "type": "integer",
                                "description": "1-based row number of the last row in the group (inclusive)."
                            }
                        },
                        "required": ["startRowIndex", "endRowIndex"],
                        "additionalProperties": false
                    },
                    "description": "Array of row ranges to group. Each entry is {startRowIndex, endRowIndex} using 1-based row numbers."
                }
            },
            "required": ["spreadsheetId", "groups"],
            "additionalProperties": false
        }),
        |args, ctx| async move {
            let args: GroupRowsArgs = parse_args(args)?;
            if args.groups.is_empty() {
                return Err(ToolError::user("groups must contain at least one range."));
            }

            let sheets = ctx.google.sheets();
            tracing::info!("Grouping rows in spreadsheet {}", args.spreadsheet_id);

            let sheet_id = sheets_helpers::resolve_sheet_id(
                &sheets,
                &args.spreadsheet_id,
                args.sheet_name.as_deref(),
            )
            .await?;

            let requests: Vec<Value> = args
                .groups
                .iter()
                .map(|g| {
                    json!({
                        "addDimensionGroup": {
                            "range": {
                                "sheetId": sheet_id,
                                "dimension": "ROWS",
                                "startIndex": g.start_row_index - 1,
                                "endIndex": g.end_row_index
                            }
                        }
                    })
                })
                .collect();

            sheets
                .batch_update(&args.spreadsheet_id, &requests)
                .await
                .map_err(|e| ToolError::user(format!("Failed to group rows: {}", e.message)))?;

            Ok(format!(
                "Successfully created {} row group(s).",
                args.groups.len()
            ))
        },
    );
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UngroupAllRowsArgs {
    spreadsheet_id: String,
    #[serde(default)]
    sheet_name: Option<String>,
    #[serde(default)]
    total_rows: Option<i64>,
}

fn register_ungroup_all_rows(registry: &mut ToolRegistry) {
    registry.add(
        "ungroupAllRows",
        "Removes all row groupings from a sheet by deleting the entire row dimension group. Use before re-running groupRows to prevent duplicate collapse widgets from accumulating across report refreshes.",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop(),
                "sheetName": {
                    "type": "string",
                    "description": "Name of the sheet/tab. Defaults to the first sheet if not provided."
                },
                "totalRows": {
                    "type": "integer",
                    "default": 500,
                    "description": "Number of rows to clear groups from (default: 500). Set higher if the sheet has more rows."
                }
            },
            "required": ["spreadsheetId"],
            "additionalProperties": false
        }),
        |args, ctx| async move {
            let args: UngroupAllRowsArgs = parse_args(args)?;
            let sheets = ctx.google.sheets();
            tracing::info!(
                "Removing all row groups from spreadsheet {}",
                args.spreadsheet_id
            );

            let sheet_id = sheets_helpers::resolve_sheet_id(
                &sheets,
                &args.spreadsheet_id,
                args.sheet_name.as_deref(),
            )
            .await?;

            let total_rows = args.total_rows.unwrap_or(500);
            let request = json!({
                "deleteDimensionGroup": {
                    "range": {
                        "sheetId": sheet_id,
                        "dimension": "ROWS",
                        "startIndex": 0,
                        "endIndex": total_rows
                    }
                }
            });

            // deleteDimensionGroup removes one level at a time; call repeatedly until no groups remain
            let mut removed = 0usize;
            while removed < 64 {
                match sheets
                    .batch_update(&args.spreadsheet_id, std::slice::from_ref(&request))
                    .await
                {
                    Ok(_) => removed += 1,
                    Err(_) => break,
                }
            }

            Ok(format!(
                "Successfully removed all row groups ({removed} level(s) cleared)."
            ))
        },
    );
}
