use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::error::{ToolError, ToolResult};
use crate::mcp::ToolRegistry;
use crate::sheets_helpers;
use crate::types::{spreadsheet_cell_value_schema, spreadsheet_id_prop};

use super::{parse_args, validate_cell_values, validate_non_empty, validate_value_input_option};

pub fn register(registry: &mut ToolRegistry) {
    register_create_table(registry);
    register_list_tables(registry);
    register_get_table(registry);
    register_delete_table(registry);
    register_update_table_range(registry);
    register_append_table_rows(registry);
    register_insert_chart(registry);
    register_delete_chart(registry);
}

fn format_table_a1_range(range: &Value, sheet_name: Option<&str>) -> ToolResult<String> {
    let start_row = range
        .get("startRowIndex")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let start_col = range
        .get("startColumnIndex")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let end_row = (range
        .get("endRowIndex")
        .and_then(|v| v.as_i64())
        .unwrap_or(1)
        - 1)
    .max(0);
    let end_col = (range
        .get("endColumnIndex")
        .and_then(|v| v.as_i64())
        .unwrap_or(1)
        - 1)
    .max(0);

    let start_a1 = sheets_helpers::row_col_to_a1(start_row, start_col)?;
    let end_a1 = sheets_helpers::row_col_to_a1(end_row, end_col)?;
    match sheet_name {
        Some(name) => Ok(format!("{name}!{start_a1}:{end_a1}")),
        None => Ok(format!("{start_a1}:{end_a1}")),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TableColumnArg {
    column_name: String,
    #[serde(default)]
    column_type: Option<String>,
    #[serde(default)]
    dropdown_values: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateTableArgs {
    spreadsheet_id: String,
    name: String,
    range: String,
    #[serde(default)]
    columns: Option<Vec<TableColumnArg>>,
    #[serde(default)]
    #[allow(dead_code)]
    has_header_row: Option<bool>,
    #[serde(default)]
    #[allow(dead_code)]
    has_footer_row: Option<bool>,
}

fn register_create_table(registry: &mut ToolRegistry) {
    registry.add(
        "createTable",
        "Creates a new named table with specific column types. Tables provide structured data with typed columns, automatic formatting, and special features like dropdown validation.",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop(),
                "name": {
                    "type": "string",
                    "minLength": 1,
                    "description": "Unique name for the table within this spreadsheet. Table names must be unique."
                },
                "range": {
                    "type": "string",
                    "description": "A1 notation range for the table (e.g., \"Sheet1!A1:E10\"). Must be within existing sheet boundaries."
                },
                "columns": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "columnName": {
                                "type": "string",
                                "minLength": 1,
                                "description": "Display name for the column header."
                            },
                            "columnType": {
                                "type": "string",
                                "enum": ["TEXT", "NUMBER", "DATE", "DROPDOWN", "CHECKBOX", "PERCENT", "CURRENCY"],
                                "description": "Data type for the column (default: TEXT)."
                            },
                            "dropdownValues": {
                                "type": "array",
                                "items": { "type": "string" },
                                "description": "Required for DROPDOWN type: list of dropdown options."
                            }
                        },
                        "required": ["columnName"],
                        "additionalProperties": false
                    },
                    "description": "Column definitions. If not specified, columns are auto-detected from first row."
                },
                "hasHeaderRow": {
                    "type": "boolean",
                    "default": true,
                    "description": "Whether the table has a header row (default: true)."
                },
                "hasFooterRow": {
                    "type": "boolean",
                    "default": false,
                    "description": "Whether the table should have a footer row (default: false)."
                }
            },
            "required": ["spreadsheetId", "name", "range"]
        }),
        |args, ctx| async move {
            let args: CreateTableArgs = parse_args(args)?;
            validate_non_empty(&args.name, "name")?;

            if let Some(ref cols) = args.columns {
                for col in cols {
                    validate_non_empty(&col.column_name, "columnName")?;
                    if let Some(ref ct) = col.column_type {
                        if !matches!(
                            ct.as_str(),
                            "TEXT"
                                | "NUMBER"
                                | "DATE"
                                | "DROPDOWN"
                                | "CHECKBOX"
                                | "PERCENT"
                                | "CURRENCY"
                        ) {
                            return Err(ToolError::user(format!("Invalid columnType \"{ct}\".")));
                        }
                        if ct == "DROPDOWN"
                            && col.dropdown_values.as_ref().is_none_or(|v| v.is_empty())
                        {
                            return Err(ToolError::user(
                                "DROPDOWN column type requires dropdownValues to be specified with at least one option.",
                            ));
                        }
                    }
                }
            }

            let sheets = ctx.google.sheets();
            tracing::info!(
                "Creating table \"{}\" in spreadsheet: {}",
                args.name,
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

            let column_properties = args.columns.as_ref().filter(|c| !c.is_empty()).map(|cols| {
                let items: Vec<Value> = cols
                    .iter()
                    .enumerate()
                    .map(|(index, col)| {
                        let mut prop = json!({
                            "columnIndex": index,
                            "columnName": col.column_name
                        });
                        if col.column_type.as_deref() == Some("DROPDOWN")
                            && let Some(ref vals) = col.dropdown_values
                            && !vals.is_empty()
                        {
                            let cond_vals: Vec<Value> = vals
                                .iter()
                                .map(|v| json!({ "userEnteredValue": v }))
                                .collect();
                            prop["dataValidationRule"] = json!({
                                "condition": {
                                    "type": "ONE_OF_LIST",
                                    "values": cond_vals
                                }
                            });
                        }
                        prop
                    })
                    .collect();
                Value::Array(items)
            });

            let table = sheets_helpers::create_table_helper(
                &sheets,
                &args.spreadsheet_id,
                &args.name,
                grid_range,
                column_properties,
            )
            .await?;

            let column_count = table
                .get("columnProperties")
                .and_then(|v| v.as_array())
                .map(|a| a.len())
                .unwrap_or(0);

            Ok(serde_json::to_string_pretty(&json!({
                "tableId": table.get("tableId").cloned().unwrap_or(Value::Null),
                "name": table.get("name").cloned().unwrap_or(Value::Null),
                "range": args.range,
                "columnCount": column_count,
                "message": format!("Table \"{}\" created successfully.", args.name)
            }))
            .unwrap_or_default())
        },
    );
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListTablesArgs {
    spreadsheet_id: String,
    #[serde(default)]
    sheet_name: Option<String>,
}

fn register_list_tables(registry: &mut ToolRegistry) {
    registry.add(
        "listTables",
        "Lists all tables in a spreadsheet or specific sheet. Use this to discover table names and IDs before performing table operations.",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop(),
                "sheetName": {
                    "type": "string",
                    "description": "Optional: filter tables to only those on this specific sheet."
                }
            },
            "required": ["spreadsheetId"],
            "additionalProperties": false
        }),
        |args, ctx| async move {
            let args: ListTablesArgs = parse_args(args)?;
            let sheets = ctx.google.sheets();
            tracing::info!("Listing tables for spreadsheet: {}", args.spreadsheet_id);

            let tables = sheets_helpers::list_all_tables(
                &sheets,
                &args.spreadsheet_id,
                args.sheet_name.as_deref(),
            )
            .await?;

            let sheet_filter = args.sheet_name.as_deref().unwrap_or("All sheets");
            if tables.is_empty() {
                return Ok(serde_json::to_string_pretty(&json!({
                    "spreadsheetId": args.spreadsheet_id,
                    "sheetFilter": sheet_filter,
                    "tables": [],
                    "message": "No tables found. Use createTable to create a table."
                }))
                .unwrap_or_default());
            }

            let mut table_list = Vec::with_capacity(tables.len());
            for item in &tables {
                let range_str = match item.table.get("range") {
                    Some(r) if r.is_object() => {
                        format_table_a1_range(r, Some(&item.sheet_name))?
                    }
                    _ => "Unknown".to_string(),
                };
                let column_count = item
                    .table
                    .get("columnProperties")
                    .and_then(|v| v.as_array())
                    .map(|a| a.len())
                    .unwrap_or(0);
                table_list.push(json!({
                    "tableId": item.table.get("tableId").cloned().unwrap_or(Value::Null),
                    "name": item.table.get("name").cloned().unwrap_or(Value::Null),
                    "sheetName": item.sheet_name,
                    "columnCount": column_count,
                    "range": range_str
                }));
            }

            Ok(serde_json::to_string_pretty(&json!({
                "spreadsheetId": args.spreadsheet_id,
                "sheetFilter": sheet_filter,
                "count": table_list.len(),
                "tables": table_list
            }))
            .unwrap_or_default())
        },
    );
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GetTableArgs {
    spreadsheet_id: String,
    table_identifier: String,
}

fn register_get_table(registry: &mut ToolRegistry) {
    registry.add(
        "getTable",
        "Gets detailed information about a specific table including its columns, range, and properties. Use the table name or ID returned by listTables.",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop(),
                "tableIdentifier": {
                    "type": "string",
                    "description": "The table name or table ID. Names are resolved first, then IDs. Use listTables to see available tables."
                }
            },
            "required": ["spreadsheetId", "tableIdentifier"],
            "additionalProperties": false
        }),
        |args, ctx| async move {
            let args: GetTableArgs = parse_args(args)?;
            let sheets = ctx.google.sheets();
            tracing::info!("Getting table details for: {}", args.table_identifier);

            let resolved = sheets_helpers::resolve_table_identifier(
                &sheets,
                &args.spreadsheet_id,
                &args.table_identifier,
            )
            .await?;

            let columns: Vec<Value> = resolved
                .table
                .get("columnProperties")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .map(|col| {
                            json!({
                                "index": col.get("columnIndex").cloned().unwrap_or(Value::Null),
                                "name": col.get("columnName").cloned().unwrap_or(Value::Null)
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();

            let range = match resolved.table.get("range") {
                Some(r) if r.is_object() => {
                    format_table_a1_range(r, Some(&resolved.sheet_name))?
                }
                _ => "Unknown".to_string(),
            };

            let column_count = columns.len();
            Ok(serde_json::to_string_pretty(&json!({
                "tableId": resolved.table.get("tableId").cloned().unwrap_or(Value::Null),
                "name": resolved.table.get("name").cloned().unwrap_or(Value::Null),
                "sheetName": resolved.sheet_name,
                "sheetId": resolved.sheet_id,
                "range": range,
                "columns": columns,
                "columnCount": column_count
            }))
            .unwrap_or_default())
        },
    );
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DeleteTableArgs {
    spreadsheet_id: String,
    table_identifier: String,
    #[serde(default)]
    delete_data: Option<bool>,
}

fn register_delete_table(registry: &mut ToolRegistry) {
    registry.add(
        "deleteTable",
        "Deletes a table from a spreadsheet. By default, only removes the table object and formatting while keeping the cell data. Optionally clears the data as well.",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop(),
                "tableIdentifier": {
                    "type": "string",
                    "description": "The table name or table ID to delete. Use listTables to see available tables."
                },
                "deleteData": {
                    "type": "boolean",
                    "default": false,
                    "description": "If true, also clears the cell data in the table range. If false (default), only removes the table object and formatting."
                }
            },
            "required": ["spreadsheetId", "tableIdentifier"],
            "additionalProperties": false
        }),
        |args, ctx| async move {
            let args: DeleteTableArgs = parse_args(args)?;
            let delete_data = args.delete_data.unwrap_or(false);
            let sheets = ctx.google.sheets();
            tracing::info!(
                "Deleting table \"{}\" from spreadsheet: {}",
                args.table_identifier,
                args.spreadsheet_id
            );

            let resolved = sheets_helpers::resolve_table_identifier(
                &sheets,
                &args.spreadsheet_id,
                &args.table_identifier,
            )
            .await?;

            let table_id = resolved
                .table
                .get("tableId")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let table_name = resolved
                .table
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("");

            sheets_helpers::delete_table_helper(&sheets, &args.spreadsheet_id, table_id).await?;

            let mut cleared_range: Option<String> = None;
            if delete_data
                && let Some(r) = resolved.table.get("range")
                && r.is_object()
            {
                let range = format_table_a1_range(r, Some(&resolved.sheet_name))?;
                sheets_helpers::clear_range(&sheets, &args.spreadsheet_id, &range).await?;
                cleared_range = Some(range);
            }

            let message = if delete_data {
                format!("Table \"{table_name}\" deleted and data cleared.")
            } else {
                format!("Table \"{table_name}\" deleted. Data preserved in range.")
            };

            Ok(serde_json::to_string_pretty(&json!({
                "tableId": resolved.table.get("tableId").cloned().unwrap_or(Value::Null),
                "name": resolved.table.get("name").cloned().unwrap_or(Value::Null),
                "deleted": true,
                "dataCleared": delete_data,
                "clearedRange": cleared_range,
                "message": message
            }))
            .unwrap_or_default())
        },
    );
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UpdateTableRangeArgs {
    spreadsheet_id: String,
    table_identifier: String,
    range: String,
}

fn register_update_table_range(registry: &mut ToolRegistry) {
    registry.add(
        "updateTableRange",
        "Modifies a table's dimensions (add/remove rows and columns) by updating its range. The new range must include the original table range.",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop(),
                "tableIdentifier": {
                    "type": "string",
                    "description": "The table name or table ID to update. Use listTables to see available tables."
                },
                "range": {
                    "type": "string",
                    "description": "New A1 notation range for the table (e.g., \"Sheet1!A1:F15\"). Must include the original table range."
                }
            },
            "required": ["spreadsheetId", "tableIdentifier", "range"],
            "additionalProperties": false
        }),
        |args, ctx| async move {
            let args: UpdateTableRangeArgs = parse_args(args)?;
            let sheets = ctx.google.sheets();
            tracing::info!(
                "Updating table range for \"{}\": {}",
                args.table_identifier,
                args.range
            );

            let resolved = sheets_helpers::resolve_table_identifier(
                &sheets,
                &args.spreadsheet_id,
                &args.table_identifier,
            )
            .await?;

            let (_, a1_range) = sheets_helpers::parse_range(&args.range);
            let sheet_name_opt = if resolved.sheet_name.is_empty() {
                None
            } else {
                Some(resolved.sheet_name.as_str())
            };
            let sheet_id = sheets_helpers::resolve_sheet_id(
                &sheets,
                &args.spreadsheet_id,
                sheet_name_opt,
            )
            .await?;
            let new_range = sheets_helpers::parse_a1_to_grid_range(&a1_range, sheet_id)?;

            let table_id = resolved
                .table
                .get("tableId")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let updated_table = sheets_helpers::update_table_range_helper(
                &sheets,
                &args.spreadsheet_id,
                table_id,
                new_range,
            )
            .await?;

            let old_range = match resolved.table.get("range") {
                Some(r) if r.is_object() => format_table_a1_range(r, None)?,
                _ => "Unknown".to_string(),
            };
            let updated_name = updated_table
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let column_count = updated_table
                .get("columnProperties")
                .and_then(|v| v.as_array())
                .map(|a| a.len())
                .unwrap_or(0);

            Ok(serde_json::to_string_pretty(&json!({
                "tableId": updated_table.get("tableId").cloned().unwrap_or(Value::Null),
                "name": updated_table.get("name").cloned().unwrap_or(Value::Null),
                "oldRange": old_range,
                "newRange": args.range,
                "columnCount": column_count,
                "message": format!("Table \"{updated_name}\" range updated successfully.")
            }))
            .unwrap_or_default())
        },
    );
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AppendTableRowsArgs {
    spreadsheet_id: String,
    table_identifier: String,
    values: Vec<Vec<Value>>,
    #[serde(default)]
    value_input_option: Option<String>,
}

fn register_append_table_rows(registry: &mut ToolRegistry) {
    registry.add(
        "appendTableRows",
        "Appends rows to the end of a table using table-aware insertion. This method respects footers and automatically inserts rows before the footer if one exists.",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop(),
                "tableIdentifier": {
                    "type": "string",
                    "description": "The table name or table ID to append rows to. Use listTables to see available tables."
                },
                "values": {
                    "type": "array",
                    "minItems": 1,
                    "items": {
                        "type": "array",
                        "items": spreadsheet_cell_value_schema()
                    },
                    "description": "2D array of values to append. Each inner array represents a row."
                },
                "valueInputOption": {
                    "type": "string",
                    "enum": ["RAW", "USER_ENTERED"],
                    "default": "USER_ENTERED",
                    "description": "How input data should be interpreted. RAW: values are stored as-is. USER_ENTERED (default): values are parsed as if typed by a user."
                }
            },
            "required": ["spreadsheetId", "tableIdentifier", "values"],
            "additionalProperties": false
        }),
        |args, ctx| async move {
            let args: AppendTableRowsArgs = parse_args(args)?;
            if args.values.is_empty() {
                return Err(ToolError::user("values must contain at least one row."));
            }
            validate_cell_values(&args.values, None, None)?;
            let input_opt = args.value_input_option.as_deref().unwrap_or("USER_ENTERED");
            validate_value_input_option(input_opt)?;

            let sheets = ctx.google.sheets();
            tracing::info!(
                "Appending {} rows to table \"{}\"",
                args.values.len(),
                args.table_identifier
            );

            let resolved = sheets_helpers::resolve_table_identifier(
                &sheets,
                &args.spreadsheet_id,
                &args.table_identifier,
            )
            .await?;

            let table_id = resolved
                .table
                .get("tableId")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let table_name = resolved
                .table
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("");

            let values_json = Value::Array(args.values.into_iter().map(Value::Array).collect());
            let (rows_appended, updated_range) = sheets_helpers::append_to_table_helper(
                &sheets,
                &args.spreadsheet_id,
                table_id,
                &values_json,
                input_opt,
            )
            .await?;

            Ok(serde_json::to_string_pretty(&json!({
                "tableId": resolved.table.get("tableId").cloned().unwrap_or(Value::Null),
                "name": resolved.table.get("name").cloned().unwrap_or(Value::Null),
                "rowsAppended": rows_appended,
                "updatedRange": updated_range,
                "message": format!("Successfully appended {rows_appended} row(s) to table \"{table_name}\".")
            }))
            .unwrap_or_default())
        },
    );
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct InsertChartArgs {
    spreadsheet_id: String,
    #[serde(default)]
    sheet_name: Option<String>,
    chart_type: String,
    #[serde(default)]
    stacked_type: Option<String>,
    #[serde(default)]
    title: Option<String>,
    data_range: String,
    #[serde(default)]
    header_row: Option<bool>,
    #[serde(default)]
    label_column_index: Option<i64>,
    #[serde(default)]
    parent_column_index: Option<i64>,
    #[serde(default)]
    value_column_index: Option<i64>,
    #[serde(default)]
    anchor_row: Option<i64>,
    #[serde(default)]
    anchor_column: Option<i64>,
    #[serde(default)]
    offset_x_pixels: Option<i64>,
    #[serde(default)]
    offset_y_pixels: Option<i64>,
    #[serde(default)]
    width_pixels: Option<i64>,
    #[serde(default)]
    height_pixels: Option<i64>,
}

fn register_insert_chart(registry: &mut ToolRegistry) {
    registry.add(
        "insertChart",
        "Inserts a chart into a Google Sheet. Supports bar, column, line, area, scatter, pie, donut, and treemap (hierarchical) chart types. For treemap charts, the data must have a label column and a parent label column (use empty string for root nodes) plus a numeric size column. Chart is placed as an overlay at the specified anchor cell.",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop(),
                "sheetName": {
                    "type": "string",
                    "description": "Name of the sheet/tab containing the data. Defaults to the first sheet."
                },
                "chartType": {
                    "type": "string",
                    "enum": ["BAR", "COLUMN", "LINE", "AREA", "SCATTER", "PIE", "DONUT", "TREEMAP"],
                    "description": "Chart type to create."
                },
                "stackedType": {
                    "type": "string",
                    "enum": ["NOT_STACKED", "STACKED", "PERCENT_STACKED"],
                    "default": "NOT_STACKED",
                    "description": "For bar/column/area charts: whether to stack series. NOT_STACKED = grouped, STACKED = absolute stacked, PERCENT_STACKED = 100% stacked."
                },
                "title": {
                    "type": "string",
                    "description": "Chart title."
                },
                "dataRange": {
                    "type": "string",
                    "description": "A1 notation range of the data (e.g., \"A1:E50\"). Include the header row if present."
                },
                "headerRow": {
                    "type": "boolean",
                    "default": true,
                    "description": "Whether the first row of the data range is a header row."
                },
                "labelColumnIndex": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "For pie/donut/treemap: 1-based column index for node labels (default: 1). For treemap this is the leaf/child label."
                },
                "parentColumnIndex": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "For treemap: 1-based column index for parent node labels. Root nodes should have an empty string in this column."
                },
                "valueColumnIndex": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "For pie/donut/treemap: 1-based column index for the numeric size/value (default: 2)."
                },
                "anchorRow": {
                    "type": "integer",
                    "minimum": 0,
                    "default": 0,
                    "description": "Row index (0-based) of the anchor cell for chart placement."
                },
                "anchorColumn": {
                    "type": "integer",
                    "minimum": 0,
                    "default": 6,
                    "description": "Column index (0-based) of the anchor cell for chart placement."
                },
                "offsetXPixels": {
                    "type": "integer",
                    "default": 0,
                    "description": "Horizontal offset in pixels from the anchor cell."
                },
                "offsetYPixels": {
                    "type": "integer",
                    "default": 0,
                    "description": "Vertical offset in pixels from the anchor cell."
                },
                "widthPixels": {
                    "type": "integer",
                    "default": 600,
                    "description": "Chart width in pixels."
                },
                "heightPixels": {
                    "type": "integer",
                    "default": 400,
                    "description": "Chart height in pixels."
                }
            },
            "required": ["spreadsheetId", "chartType", "dataRange"],
            "additionalProperties": false
        }),
        |args, ctx| async move {
            let args: InsertChartArgs = parse_args(args)?;
            if !matches!(
                args.chart_type.as_str(),
                "BAR" | "COLUMN" | "LINE" | "AREA" | "SCATTER" | "PIE" | "DONUT" | "TREEMAP"
            ) {
                return Err(ToolError::user(format!(
                    "Invalid chartType \"{}\".",
                    args.chart_type
                )));
            }
            let stacked_type = args.stacked_type.as_deref().unwrap_or("NOT_STACKED");
            if !matches!(stacked_type, "NOT_STACKED" | "STACKED" | "PERCENT_STACKED") {
                return Err(ToolError::user(format!(
                    "Invalid stackedType \"{stacked_type}\"."
                )));
            }
            if let Some(idx) = args.label_column_index
                && idx < 1
            {
                return Err(ToolError::user("labelColumnIndex must be at least 1."));
            }
            if let Some(idx) = args.parent_column_index
                && idx < 1
            {
                return Err(ToolError::user("parentColumnIndex must be at least 1."));
            }
            if let Some(idx) = args.value_column_index
                && idx < 1
            {
                return Err(ToolError::user("valueColumnIndex must be at least 1."));
            }
            let anchor_row = args.anchor_row.unwrap_or(0);
            let anchor_column = args.anchor_column.unwrap_or(6);
            if anchor_row < 0 || anchor_column < 0 {
                return Err(ToolError::user(
                    "anchorRow and anchorColumn must be non-negative.",
                ));
            }
            let header_row = args.header_row.unwrap_or(true);
            let offset_x = args.offset_x_pixels.unwrap_or(0);
            let offset_y = args.offset_y_pixels.unwrap_or(0);
            let width = args.width_pixels.unwrap_or(600);
            let height = args.height_pixels.unwrap_or(400);

            let sheets = ctx.google.sheets();
            tracing::info!(
                "Inserting {} chart into spreadsheet {}",
                args.chart_type,
                args.spreadsheet_id
            );

            let sheet_id = sheets_helpers::resolve_sheet_id(
                &sheets,
                &args.spreadsheet_id,
                args.sheet_name.as_deref(),
            )
            .await?;

            let (_, a1_range) = sheets_helpers::parse_range(&args.data_range);
            let grid_range = sheets_helpers::parse_a1_to_grid_range(&a1_range, sheet_id)?;

            let start_row = grid_range
                .get("startRowIndex")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let end_row = grid_range
                .get("endRowIndex")
                .and_then(|v| v.as_i64())
                .unwrap_or(start_row + 1);
            let start_col = grid_range
                .get("startColumnIndex")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let end_col = grid_range
                .get("endColumnIndex")
                .and_then(|v| v.as_i64())
                .unwrap_or(start_col + 1);
            let data_start_row = if header_row { start_row + 1 } else { start_row };

            let label_col = start_col + args.label_column_index.map(|i| i - 1).unwrap_or(0);
            let value_col = start_col + args.value_column_index.map(|i| i - 1).unwrap_or(1);
            let parent_col = start_col + args.parent_column_index.map(|i| i - 1).unwrap_or(0);

            let make_source_range = |col_start: i64, col_end: i64, row_start: i64| {
                json!({
                    "sources": [{
                        "sheetId": sheet_id,
                        "startRowIndex": row_start,
                        "endRowIndex": end_row,
                        "startColumnIndex": col_start,
                        "endColumnIndex": col_end
                    }]
                })
            };

            let mut chart_spec = Map::new();
            match args.chart_type.as_str() {
                "PIE" | "DONUT" => {
                    let pie_hole = if args.chart_type == "DONUT" { 0.5 } else { 0.0 };
                    chart_spec.insert(
                        "pieChart".into(),
                        json!({
                            "legendPosition": "LABELED_LEGEND",
                            "pieHole": pie_hole,
                            "domain": {
                                "data": {
                                    "sourceRange": make_source_range(label_col, label_col + 1, data_start_row)
                                }
                            },
                            "series": {
                                "data": {
                                    "sourceRange": make_source_range(value_col, value_col + 1, data_start_row)
                                }
                            }
                        }),
                    );
                }
                "TREEMAP" => {
                    chart_spec.insert(
                        "treemapChart".into(),
                        json!({
                            "labels": {
                                "sourceRange": make_source_range(label_col, label_col + 1, data_start_row)
                            },
                            "parentLabels": {
                                "sourceRange": make_source_range(parent_col, parent_col + 1, data_start_row)
                            },
                            "sizeData": {
                                "sourceRange": make_source_range(value_col, value_col + 1, data_start_row)
                            },
                            "colorData": {
                                "sourceRange": make_source_range(value_col, value_col + 1, data_start_row)
                            }
                        }),
                    );
                }
                _ => {
                    let series_count = (end_col - start_col - 1).max(0);
                    let series: Vec<Value> = (0..series_count)
                        .map(|i| {
                            json!({
                                "series": {
                                    "sourceRange": {
                                        "sources": [{
                                            "sheetId": sheet_id,
                                            "startRowIndex": start_row,
                                            "endRowIndex": end_row,
                                            "startColumnIndex": start_col + 1 + i,
                                            "endColumnIndex": start_col + 2 + i
                                        }]
                                    }
                                },
                                "targetAxis": "LEFT_AXIS"
                            })
                        })
                        .collect();

                    chart_spec.insert(
                        "basicChart".into(),
                        json!({
                            "chartType": args.chart_type,
                            "stackedType": stacked_type,
                            "legendPosition": "BOTTOM_LEGEND",
                            "axis": [
                                { "position": "BOTTOM_AXIS", "title": "" },
                                { "position": "LEFT_AXIS", "title": "" }
                            ],
                            "domains": [{
                                "domain": {
                                    "sourceRange": {
                                        "sources": [{
                                            "sheetId": sheet_id,
                                            "startRowIndex": start_row,
                                            "endRowIndex": end_row,
                                            "startColumnIndex": start_col,
                                            "endColumnIndex": start_col + 1
                                        }]
                                    }
                                },
                                "reversed": false
                            }],
                            "series": series,
                            "headerCount": if header_row { 1 } else { 0 }
                        }),
                    );
                }
            }

            if let Some(ref title) = args.title
                && !title.is_empty()
            {
                chart_spec.insert("title".into(), json!(title));
            }

            let response = sheets
                .batch_update(
                    &args.spreadsheet_id,
                    &[json!({
                        "addChart": {
                            "chart": {
                                "spec": Value::Object(chart_spec),
                                "position": {
                                    "overlayPosition": {
                                        "anchorCell": {
                                            "sheetId": sheet_id,
                                            "rowIndex": anchor_row,
                                            "columnIndex": anchor_column
                                        },
                                        "offsetXPixels": offset_x,
                                        "offsetYPixels": offset_y,
                                        "widthPixels": width,
                                        "heightPixels": height
                                    }
                                }
                            }
                        }
                    })],
                )
                .await
                .map_err(|e| ToolError::user(format!("Failed to insert chart: {}", e.message)))?;

            let chart_id = response
                .get("replies")
                .and_then(|r| r.get(0))
                .and_then(|r| r.get("addChart"))
                .and_then(|a| a.get("chart"))
                .and_then(|c| c.get("chartId"))
                .and_then(|v| v.as_i64());

            match chart_id {
                Some(id) => Ok(format!("Chart created successfully (Chart ID: {id}).")),
                None => Ok("Chart created successfully.".to_string()),
            }
        },
    );
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DeleteChartArgs {
    spreadsheet_id: String,
    chart_id: i64,
}

fn register_delete_chart(registry: &mut ToolRegistry) {
    registry.add(
        "deleteChart",
        "Deletes a chart from a Google Spreadsheet by chart ID. The chart ID is returned when a chart is created with insertChart.",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop(),
                "chartId": {
                    "type": "integer",
                    "description": "The numeric chart ID to delete."
                }
            },
            "required": ["spreadsheetId", "chartId"],
            "additionalProperties": false
        }),
        |args, ctx| async move {
            let args: DeleteChartArgs = parse_args(args)?;
            let sheets = ctx.google.sheets();
            tracing::info!(
                "Deleting chart {} from spreadsheet {}",
                args.chart_id,
                args.spreadsheet_id
            );

            sheets
                .batch_update(
                    &args.spreadsheet_id,
                    &[json!({
                        "deleteEmbeddedObject": {
                            "objectId": args.chart_id
                        }
                    })],
                )
                .await
                .map_err(|e| ToolError::user(format!("Failed to delete chart: {}", e.message)))?;

            Ok(format!("Chart {} deleted successfully.", args.chart_id))
        },
    );
}
