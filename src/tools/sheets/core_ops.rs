use serde::Deserialize;
use serde_json::{Value, json};

use crate::drive_query::escape_drive_query;
use crate::error::ToolError;
use crate::mcp::ToolRegistry;
use crate::sheets_helpers;
use crate::types::{spreadsheet_cell_value_schema, spreadsheet_id_prop};

use super::{parse_args, validate_cell_values, validate_non_empty, validate_value_input_option};

pub fn register(registry: &mut ToolRegistry) {
    register_read_spreadsheet(registry);
    register_write_spreadsheet(registry);
    register_batch_write(registry);
    register_append_rows(registry);
    register_clear_range(registry);
    register_get_spreadsheet_info(registry);
    register_add_sheet(registry);
    register_create_spreadsheet(registry);
    register_list_spreadsheets(registry);
    register_delete_sheet(registry);
    register_rename_sheet(registry);
    register_duplicate_sheet(registry);
    register_copy_sheet_to(registry);
    register_insert_rows(registry);
    register_delete_rows(registry);
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReadSpreadsheetArgs {
    spreadsheet_id: String,
    range: String,
    #[serde(default)]
    value_render_option: Option<String>,
}

fn register_read_spreadsheet(registry: &mut ToolRegistry) {
    registry.add(
        "readSpreadsheet",
        "Reads data from a range in a spreadsheet. Returns rows as arrays. Use A1 notation for the range (e.g., \"Sheet1!A1:C10\").",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop(),
                "range": {
                    "type": "string",
                    "description": "A1 notation range to read (e.g., \"A1:B10\" or \"Sheet1!A1:B10\")."
                },
                "valueRenderOption": {
                    "type": "string",
                    "enum": ["FORMATTED_VALUE", "UNFORMATTED_VALUE", "FORMULA"],
                    "default": "FORMATTED_VALUE",
                    "description": "How values should be rendered in the output."
                }
            },
            "required": ["spreadsheetId", "range"],
            "additionalProperties": false
        }),
        |args, ctx| async move {
            let args: ReadSpreadsheetArgs = parse_args(args)?;
            let render_opt = args
                .value_render_option
                .as_deref()
                .unwrap_or("FORMATTED_VALUE");
            if !matches!(
                render_opt,
                "FORMATTED_VALUE" | "UNFORMATTED_VALUE" | "FORMULA"
            ) {
                return Err(ToolError::user(format!(
                    "Invalid valueRenderOption \"{render_opt}\"."
                )));
            }

            let sheets = ctx.google.sheets();
            tracing::info!(
                "Reading spreadsheet {}, range: {}",
                args.spreadsheet_id,
                args.range
            );

            let response = sheets_helpers::read_range(
                &sheets,
                &args.spreadsheet_id,
                &args.range,
                render_opt,
            )
            .await?;
            let values = response
                .get("values")
                .cloned()
                .unwrap_or_else(|| Value::Array(Vec::new()));
            Ok(serde_json::to_string_pretty(&json!({
                "range": args.range,
                "values": values
            }))
            .unwrap_or_default())
        },
    );
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WriteSpreadsheetArgs {
    spreadsheet_id: String,
    range: String,
    values: Vec<Vec<Value>>,
    #[serde(default)]
    value_input_option: Option<String>,
}

fn register_write_spreadsheet(registry: &mut ToolRegistry) {
    registry.add(
        "writeSpreadsheet",
        "Writes data to a range in a spreadsheet, overwriting existing values. Use appendRows to add data without overwriting.",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop(),
                "range": {
                    "type": "string",
                    "description": "A1 notation range to write to (e.g., \"A1:B2\" or \"Sheet1!A1:B2\")."
                },
                "values": {
                    "type": "array",
                    "maxItems": 500,
                    "items": {
                        "type": "array",
                        "maxItems": 500,
                        "items": spreadsheet_cell_value_schema()
                    },
                    "description": "2D array of values to write. Each inner array represents a row."
                },
                "valueInputOption": {
                    "type": "string",
                    "enum": ["RAW", "USER_ENTERED"],
                    "default": "USER_ENTERED",
                    "description": "How input data should be interpreted. RAW: values are stored as-is. USER_ENTERED: values are parsed as if typed by a user."
                }
            },
            "required": ["spreadsheetId", "range", "values"],
            "additionalProperties": false
        }),
        |args, ctx| async move {
            let args: WriteSpreadsheetArgs = parse_args(args)?;
            validate_cell_values(&args.values, Some(500), Some(500))?;
            let input_opt = args.value_input_option.as_deref().unwrap_or("USER_ENTERED");
            validate_value_input_option(input_opt)?;

            let sheets = ctx.google.sheets();
            tracing::info!(
                "Writing to spreadsheet {}, range: {}",
                args.spreadsheet_id,
                args.range
            );

            let values_json = Value::Array(args.values.into_iter().map(Value::Array).collect());
            let response = sheets_helpers::write_range(
                &sheets,
                &args.spreadsheet_id,
                &args.range,
                &values_json,
                input_opt,
            )
            .await?;

            let updated_cells = response
                .get("updatedCells")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let updated_rows = response
                .get("updatedRows")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let updated_columns = response
                .get("updatedColumns")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);

            Ok(format!(
                "Successfully wrote {updated_cells} cells ({updated_rows} rows, {updated_columns} columns) to range {}.",
                args.range
            ))
        },
    );
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BatchWriteEntry {
    range: String,
    values: Vec<Vec<Value>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BatchWriteArgs {
    spreadsheet_id: String,
    data: Vec<BatchWriteEntry>,
    #[serde(default)]
    value_input_option: Option<String>,
}

fn register_batch_write(registry: &mut ToolRegistry) {
    registry.add(
        "batchWrite",
        "Writes data to multiple ranges in a single API call. More efficient than multiple separate writeSpreadsheet calls when updating several ranges at once.",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop(),
                "data": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 100,
                    "items": {
                        "type": "object",
                        "properties": {
                            "range": {
                                "type": "string",
                                "description": "A1 notation range (e.g., \"Sheet1!A1:B2\")."
                            },
                            "values": {
                                "type": "array",
                                "items": {
                                    "type": "array",
                                    "items": spreadsheet_cell_value_schema()
                                },
                                "description": "2D array of values to write. Each inner array represents a row."
                            }
                        },
                        "required": ["range", "values"],
                        "additionalProperties": false
                    },
                    "description": "Array of range+values pairs to write in a single batch."
                },
                "valueInputOption": {
                    "type": "string",
                    "enum": ["RAW", "USER_ENTERED"],
                    "default": "USER_ENTERED",
                    "description": "How input data should be interpreted. RAW: values are stored as-is. USER_ENTERED: values are parsed as if typed by a user."
                }
            },
            "required": ["spreadsheetId", "data"],
            "additionalProperties": false
        }),
        |args, ctx| async move {
            let args: BatchWriteArgs = parse_args(args)?;
            if args.data.is_empty() || args.data.len() > 100 {
                return Err(ToolError::user(
                    "data must contain between 1 and 100 range entries.",
                ));
            }
            for entry in &args.data {
                validate_cell_values(&entry.values, None, None)?;
            }
            let input_opt = args.value_input_option.as_deref().unwrap_or("USER_ENTERED");
            validate_value_input_option(input_opt)?;

            let sheets = ctx.google.sheets();
            let range_count = args.data.len();
            let range_names: Vec<&str> = args.data.iter().map(|d| d.range.as_str()).collect();
            tracing::info!(
                "Batch writing to {} range(s) in spreadsheet {}: {}",
                range_count,
                args.spreadsheet_id,
                range_names.join(", ")
            );

            let data_payload: Vec<Value> = args
                .data
                .into_iter()
                .map(|d| json!({ "range": d.range, "values": d.values }))
                .collect();

            let response = sheets
                .values_batch_update(
                    &args.spreadsheet_id,
                    &json!({
                        "valueInputOption": input_opt,
                        "data": data_payload
                    }),
                )
                .await
                .map_err(|e| {
                    if e.status == Some(404) {
                        ToolError::user(format!(
                            "Spreadsheet not found (ID: {}). Check the ID.",
                            args.spreadsheet_id
                        ))
                    } else if e.status == Some(403) {
                        ToolError::user(format!(
                            "Permission denied for spreadsheet (ID: {}). Ensure you have write access.",
                            args.spreadsheet_id
                        ))
                    } else {
                        ToolError::user(format!(
                            "Failed to batch write to spreadsheet: {}",
                            e.message
                        ))
                    }
                })?;

            let total_cells = response
                .get("totalUpdatedCells")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let total_rows = response
                .get("totalUpdatedRows")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let total_columns = response
                .get("totalUpdatedColumns")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let total_sheets = response
                .get("totalUpdatedSheets")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);

            Ok(format!(
                "Successfully batch-wrote {total_cells} cells ({total_rows} rows, {total_columns} columns) across {total_sheets} sheet(s) in {range_count} range(s)."
            ))
        },
    );
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AppendRowsArgs {
    spreadsheet_id: String,
    range: String,
    values: Vec<Vec<Value>>,
    #[serde(default)]
    value_input_option: Option<String>,
}

fn register_append_rows(registry: &mut ToolRegistry) {
    registry.add(
        "appendRows",
        "Appends rows to the end of a sheet. Data is added after the last row with content in the specified range.",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop(),
                "range": {
                    "type": "string",
                    "description": "A1 notation range indicating where to append (e.g., \"A1\" or \"Sheet1!A1\"). Data will be appended starting from this range."
                },
                "values": {
                    "type": "array",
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
                    "description": "How input data should be interpreted. RAW: values are stored as-is. USER_ENTERED: values are parsed as if typed by a user."
                }
            },
            "required": ["spreadsheetId", "range", "values"],
            "additionalProperties": false
        }),
        |args, ctx| async move {
            let args: AppendRowsArgs = parse_args(args)?;
            validate_cell_values(&args.values, None, None)?;
            let input_opt = args.value_input_option.as_deref().unwrap_or("USER_ENTERED");
            validate_value_input_option(input_opt)?;

            let sheets = ctx.google.sheets();
            tracing::info!(
                "Appending rows to spreadsheet {}, starting at: {}",
                args.spreadsheet_id,
                args.range
            );

            let values_json = Value::Array(args.values.into_iter().map(Value::Array).collect());
            let response = sheets_helpers::append_values(
                &sheets,
                &args.spreadsheet_id,
                &args.range,
                &values_json,
                input_opt,
            )
            .await?;

            let updates = response.get("updates");
            let updated_cells = updates
                .and_then(|u| u.get("updatedCells"))
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let updated_rows = updates
                .and_then(|u| u.get("updatedRows"))
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let updated_range = updates
                .and_then(|u| u.get("updatedRange"))
                .and_then(|v| v.as_str())
                .unwrap_or(&args.range);

            Ok(format!(
                "Successfully appended {updated_rows} row(s) ({updated_cells} cells) to spreadsheet. Updated range: {updated_range}"
            ))
        },
    );
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ClearRangeArgs {
    spreadsheet_id: String,
    range: String,
}

fn register_clear_range(registry: &mut ToolRegistry) {
    registry.add(
        "clearRange",
        "Clears all cell values in a range without deleting the cells themselves. Formatting is preserved.",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop(),
                "range": {
                    "type": "string",
                    "description": "A1 notation range to clear (e.g., \"A1:B10\" or \"Sheet1!A1:B10\")."
                }
            },
            "required": ["spreadsheetId", "range"],
            "additionalProperties": false
        }),
        |args, ctx| async move {
            let args: ClearRangeArgs = parse_args(args)?;
            let sheets = ctx.google.sheets();
            tracing::info!(
                "Clearing range {} in spreadsheet {}",
                args.range,
                args.spreadsheet_id
            );

            let response =
                sheets_helpers::clear_range(&sheets, &args.spreadsheet_id, &args.range).await?;
            let cleared_range = response
                .get("clearedRange")
                .and_then(|v| v.as_str())
                .unwrap_or(&args.range);

            Ok(format!("Successfully cleared range {cleared_range}."))
        },
    );
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GetSpreadsheetInfoArgs {
    spreadsheet_id: String,
}

fn register_get_spreadsheet_info(registry: &mut ToolRegistry) {
    registry.add(
        "getSpreadsheetInfo",
        "Gets metadata about a spreadsheet including its title, URL, and a list of all sheets with their dimensions.",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop()
            },
            "required": ["spreadsheetId"],
            "additionalProperties": false
        }),
        |args, ctx| async move {
            let args: GetSpreadsheetInfoArgs = parse_args(args)?;
            let sheets = ctx.google.sheets();
            tracing::info!("Getting info for spreadsheet: {}", args.spreadsheet_id);

            let metadata =
                sheets_helpers::get_spreadsheet_metadata(&sheets, &args.spreadsheet_id).await?;
            let id = metadata
                .get("spreadsheetId")
                .and_then(|v| v.as_str())
                .unwrap_or(&args.spreadsheet_id);
            let title = metadata
                .get("properties")
                .and_then(|p| p.get("title"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("Untitled");

            let sheet_list: Vec<Value> = metadata
                .get("sheets")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .map(|sheet| {
                            let props = sheet.get("properties");
                            let s_title = props
                                .and_then(|p| p.get("title"))
                                .and_then(|v| v.as_str())
                                .filter(|s| !s.is_empty())
                                .unwrap_or("Untitled");
                            let sheet_id = props.and_then(|p| p.get("sheetId")).cloned();
                            let gp = props.and_then(|p| p.get("gridProperties"));
                            let rows = gp
                                .and_then(|g| g.get("rowCount"))
                                .and_then(|v| v.as_i64())
                                .unwrap_or(0);
                            let columns = gp
                                .and_then(|g| g.get("columnCount"))
                                .and_then(|v| v.as_i64())
                                .unwrap_or(0);
                            let hidden = props
                                .and_then(|p| p.get("hidden"))
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false);
                            let mut obj = json!({
                                "title": s_title,
                                "rows": rows,
                                "columns": columns,
                                "hidden": hidden,
                            });
                            if let Some(sid) = sheet_id {
                                obj["sheetId"] = sid;
                            }
                            obj
                        })
                        .collect()
                })
                .unwrap_or_default();

            Ok(serde_json::to_string_pretty(&json!({
                "title": title,
                "id": id,
                "url": format!("https://docs.google.com/spreadsheets/d/{id}"),
                "sheets": sheet_list
            }))
            .unwrap_or_default())
        },
    );
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AddSheetArgs {
    spreadsheet_id: String,
    sheet_title: String,
}

fn register_add_sheet(registry: &mut ToolRegistry) {
    registry.add(
        "addSheet",
        "Adds a new sheet (tab) to an existing spreadsheet. Returns the new sheet's title and ID.",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop(),
                "sheetTitle": {
                    "type": "string",
                    "minLength": 1,
                    "description": "Title for the new sheet/tab."
                }
            },
            "required": ["spreadsheetId", "sheetTitle"],
            "additionalProperties": false
        }),
        |args, ctx| async move {
            let args: AddSheetArgs = parse_args(args)?;
            validate_non_empty(&args.sheet_title, "sheetTitle")?;
            let sheets = ctx.google.sheets();
            tracing::info!(
                "Adding sheet \"{}\" to spreadsheet {}",
                args.sheet_title,
                args.spreadsheet_id
            );

            let response =
                sheets_helpers::add_sheet(&sheets, &args.spreadsheet_id, &args.sheet_title).await?;
            let added = response
                .get("replies")
                .and_then(|r| r.get(0))
                .and_then(|r| r.get("addSheet"))
                .and_then(|a| a.get("properties"))
                .ok_or_else(|| {
                    ToolError::user("Failed to add sheet - no sheet properties returned.")
                })?;

            let title = added
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or(&args.sheet_title);
            let sheet_id = added
                .get("sheetId")
                .and_then(|v| v.as_i64())
                .map(|n| n.to_string())
                .unwrap_or_else(|| "undefined".to_string());

            Ok(format!(
                "Successfully added sheet \"{title}\" (Sheet ID: {sheet_id}) to spreadsheet."
            ))
        },
    );
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateSpreadsheetArgs {
    title: String,
    #[serde(default)]
    parent_folder_id: Option<String>,
    #[serde(default)]
    initial_data: Option<Vec<Vec<Value>>>,
}

fn register_create_spreadsheet(registry: &mut ToolRegistry) {
    registry.add(
        "createSpreadsheet",
        "Creates a new spreadsheet. Optionally places it in a specific folder and populates it with initial data.",
        json!({
            "type": "object",
            "properties": {
                "title": {
                    "type": "string",
                    "minLength": 1,
                    "description": "Title for the new spreadsheet."
                },
                "parentFolderId": {
                    "type": "string",
                    "description": "ID of folder where spreadsheet should be created. If not provided, creates in Drive root."
                },
                "initialData": {
                    "type": "array",
                    "items": {
                        "type": "array",
                        "items": spreadsheet_cell_value_schema()
                    },
                    "description": "Optional initial data to populate in the first sheet. Each inner array represents a row."
                }
            },
            "required": ["title"],
            "additionalProperties": false
        }),
        |args, ctx| async move {
            let args: CreateSpreadsheetArgs = parse_args(args)?;
            validate_non_empty(&args.title, "title")?;
            if let Some(ref data) = args.initial_data {
                validate_cell_values(data, None, None)?;
            }

            let drive = ctx.google.drive();
            let sheets = ctx.google.sheets();
            tracing::info!("Creating new spreadsheet \"{}\"", args.title);

            let mut metadata = json!({
                "name": args.title,
                "mimeType": "application/vnd.google-apps.spreadsheet"
            });
            if let Some(ref folder_id) = args.parent_folder_id
                && !folder_id.is_empty()
            {
                metadata["parents"] = json!([folder_id]);
            }

            let drive_response = drive
                .files_create(
                    &[
                        ("fields", "id,name,webViewLink".to_string()),
                        ("supportsAllDrives", "true".to_string()),
                    ],
                    &metadata,
                )
                .await
                .map_err(|e| {
                    if e.status == Some(404) {
                        ToolError::user("Parent folder not found. Check the folder ID.")
                    } else if e.status == Some(403) {
                        ToolError::user(
                            "Permission denied. Make sure you have write access to the destination folder.",
                        )
                    } else {
                        ToolError::user(format!("Failed to create spreadsheet: {}", e.message))
                    }
                })?;

            let spreadsheet_id = drive_response
                .get("id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| ToolError::user("Failed to create spreadsheet - no ID returned."))?;

            let mut initial_data_status: Option<&'static str> = None;
            if let Some(initial_data) = args.initial_data
                && !initial_data.is_empty()
            {
                let values_json =
                    Value::Array(initial_data.into_iter().map(Value::Array).collect());
                match sheets_helpers::write_range(
                    &sheets,
                    spreadsheet_id,
                    "A1",
                    &values_json,
                    "USER_ENTERED",
                )
                .await
                {
                    Ok(_) => initial_data_status = Some("added"),
                    Err(err) => {
                        tracing::warn!(
                            "Spreadsheet created but failed to add initial data: {err}"
                        );
                        initial_data_status = Some("failed");
                    }
                }
            }

            let mut out = json!({
                "id": spreadsheet_id,
                "name": drive_response.get("name").cloned().unwrap_or(Value::Null),
                "url": drive_response.get("webViewLink").cloned().unwrap_or(Value::Null),
            });
            if let Some(status) = initial_data_status {
                out["initialData"] = json!(status);
            }
            Ok(serde_json::to_string_pretty(&out).unwrap_or_default())
        },
    );
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListSpreadsheetsArgs {
    #[serde(default)]
    max_results: Option<i64>,
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    order_by: Option<String>,
}

fn register_list_spreadsheets(registry: &mut ToolRegistry) {
    registry.add(
        "listSpreadsheets",
        "Lists spreadsheets in your Drive, optionally filtered by name or content.",
        json!({
            "type": "object",
            "properties": {
                "maxResults": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 100,
                    "default": 20,
                    "description": "Maximum number of spreadsheets to return (1-100)."
                },
                "query": {
                    "type": "string",
                    "description": "Search query to filter spreadsheets by name or content."
                },
                "orderBy": {
                    "type": "string",
                    "enum": ["name", "modifiedTime", "createdTime"],
                    "default": "modifiedTime",
                    "description": "Sort order for results."
                }
            },
            "additionalProperties": false
        }),
        |args, ctx| async move {
            let args: ListSpreadsheetsArgs = parse_args(args)?;
            let max_results = args.max_results.unwrap_or(20);
            if !(1..=100).contains(&max_results) {
                return Err(ToolError::user("maxResults must be between 1 and 100."));
            }
            let order_by = args.order_by.as_deref().unwrap_or("modifiedTime");
            if !matches!(order_by, "name" | "modifiedTime" | "createdTime") {
                return Err(ToolError::user(format!("Invalid orderBy \"{order_by}\".")));
            }

            let drive = ctx.google.drive();
            tracing::info!(
                "Listing Google Sheets. Query: {}, Max: {}, Order: {}",
                args.query.as_deref().unwrap_or("none"),
                max_results,
                order_by
            );

            let has_query = args.query.as_deref().is_some_and(|q| !q.is_empty());
            let mut query_string =
                "mimeType='application/vnd.google-apps.spreadsheet' and trashed=false".to_string();
            if let Some(ref q) = args.query
                && !q.is_empty()
            {
                let escaped = escape_drive_query(q);
                query_string.push_str(&format!(
                    " and (name contains '{escaped}' or fullText contains '{escaped}')"
                ));
            }

            let mut params = vec![
                ("q", query_string),
                ("pageSize", max_results.to_string()),
                (
                    "fields",
                    "files(id,name,modifiedTime,createdTime,size,webViewLink,owners(displayName,emailAddress))"
                        .to_string(),
                ),
                ("supportsAllDrives", "true".to_string()),
                ("includeItemsFromAllDrives", "true".to_string()),
            ];
            // Drive rejects `orderBy` when `q` contains a `fullText` clause.
            if !has_query {
                params.push(("orderBy", order_by.to_string()));
            }

            let response = drive.files_list(&params).await.map_err(|e| {
                if e.status == Some(403) {
                    ToolError::user(
                        "Permission denied. Make sure you have granted Google Drive access to the application.",
                    )
                } else {
                    ToolError::user(format!("Failed to list spreadsheets: {}", e.message))
                }
            })?;

            let files = response
                .get("files")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();

            let spreadsheets: Vec<Value> = files
                .iter()
                .map(|file| {
                    let owner = file
                        .get("owners")
                        .and_then(|o| o.get(0))
                        .and_then(|o| o.get("displayName"))
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .map(|s| json!(s))
                        .unwrap_or(Value::Null);
                    json!({
                        "id": file.get("id").cloned().unwrap_or(Value::Null),
                        "name": file.get("name").cloned().unwrap_or(Value::Null),
                        "modifiedTime": file.get("modifiedTime").cloned().unwrap_or(Value::Null),
                        "owner": owner,
                        "url": file.get("webViewLink").cloned().unwrap_or(Value::Null),
                    })
                })
                .collect();

            Ok(serde_json::to_string_pretty(&json!({ "spreadsheets": spreadsheets }))
                .unwrap_or_default())
        },
    );
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DeleteSheetArgs {
    spreadsheet_id: String,
    sheet_id: i64,
}

fn register_delete_sheet(registry: &mut ToolRegistry) {
    registry.add(
        "deleteSheet",
        "Deletes a sheet (tab) from a spreadsheet. Use getSpreadsheetInfo to find the numeric sheet ID.",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop(),
                "sheetId": {
                    "type": "integer",
                    "description": "The numeric sheet ID to delete. Use getSpreadsheetInfo to find sheet IDs."
                }
            },
            "required": ["spreadsheetId", "sheetId"],
            "additionalProperties": false
        }),
        |args, ctx| async move {
            let args: DeleteSheetArgs = parse_args(args)?;
            let sheets = ctx.google.sheets();
            tracing::info!(
                "Deleting sheet ID {} from spreadsheet {}",
                args.sheet_id,
                args.spreadsheet_id
            );

            sheets
                .batch_update(
                    &args.spreadsheet_id,
                    &[json!({
                        "deleteSheet": {
                            "sheetId": args.sheet_id
                        }
                    })],
                )
                .await
                .map_err(|e| ToolError::user(format!("Failed to delete sheet: {}", e.message)))?;

            Ok(format!(
                "Successfully deleted sheet (ID: {}) from spreadsheet.",
                args.sheet_id
            ))
        },
    );
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RenameSheetArgs {
    spreadsheet_id: String,
    sheet_id: i64,
    new_name: String,
}

fn register_rename_sheet(registry: &mut ToolRegistry) {
    registry.add(
        "renameSheet",
        "Renames a sheet (tab) in a spreadsheet. Use getSpreadsheetInfo to find the numeric sheet ID.",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop(),
                "sheetId": {
                    "type": "integer",
                    "description": "The numeric sheet ID to rename. Use getSpreadsheetInfo to find sheet IDs."
                },
                "newName": {
                    "type": "string",
                    "minLength": 1,
                    "description": "The new name for the sheet."
                }
            },
            "required": ["spreadsheetId", "sheetId", "newName"],
            "additionalProperties": false
        }),
        |args, ctx| async move {
            let args: RenameSheetArgs = parse_args(args)?;
            validate_non_empty(&args.new_name, "newName")?;
            let sheets = ctx.google.sheets();
            tracing::info!(
                "Renaming sheet ID {} to \"{}\" in spreadsheet {}",
                args.sheet_id,
                args.new_name,
                args.spreadsheet_id
            );

            sheets
                .batch_update(
                    &args.spreadsheet_id,
                    &[json!({
                        "updateSheetProperties": {
                            "properties": {
                                "sheetId": args.sheet_id,
                                "title": args.new_name
                            },
                            "fields": "title"
                        }
                    })],
                )
                .await
                .map_err(|e| ToolError::user(format!("Failed to rename sheet: {}", e.message)))?;

            Ok(format!(
                "Successfully renamed sheet (ID: {}) to \"{}\".",
                args.sheet_id, args.new_name
            ))
        },
    );
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DuplicateSheetArgs {
    spreadsheet_id: String,
    sheet_id: i64,
    #[serde(default)]
    new_sheet_name: Option<String>,
}

fn register_duplicate_sheet(registry: &mut ToolRegistry) {
    registry.add(
        "duplicateSheet",
        "Duplicates a sheet (tab) within a spreadsheet, copying all values, formulas, formatting, validations, and conditional formatting. Use getSpreadsheetInfo to find the numeric sheet ID.",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop(),
                "sheetId": {
                    "type": "integer",
                    "description": "The numeric sheet ID to duplicate. Use getSpreadsheetInfo to find sheet IDs."
                },
                "newSheetName": {
                    "type": "string",
                    "minLength": 1,
                    "description": "Name for the duplicated sheet. If omitted, Google auto-names it \"Copy of <original>\"."
                }
            },
            "required": ["spreadsheetId", "sheetId"],
            "additionalProperties": false
        }),
        |args, ctx| async move {
            let args: DuplicateSheetArgs = parse_args(args)?;
            if let Some(ref name) = args.new_sheet_name {
                validate_non_empty(name, "newSheetName")?;
            }
            let sheets = ctx.google.sheets();
            tracing::info!(
                "Duplicating sheet ID {} in spreadsheet {}",
                args.sheet_id,
                args.spreadsheet_id
            );

            let mut dup = json!({ "sourceSheetId": args.sheet_id });
            if let Some(ref name) = args.new_sheet_name {
                dup["newSheetName"] = json!(name);
            }

            let response = sheets
                .batch_update(&args.spreadsheet_id, &[json!({ "duplicateSheet": dup })])
                .await
                .map_err(|e| {
                    ToolError::user(format!("Failed to duplicate sheet: {}", e.message))
                })?;

            let duplicated = response
                .get("replies")
                .and_then(|r| r.get(0))
                .and_then(|r| r.get("duplicateSheet"))
                .and_then(|d| d.get("properties"))
                .ok_or_else(|| {
                    ToolError::user("Failed to duplicate sheet - no sheet properties returned.")
                })?;

            let title = duplicated
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let sheet_id = duplicated
                .get("sheetId")
                .and_then(|v| v.as_i64())
                .map(|n| n.to_string())
                .unwrap_or_else(|| "undefined".to_string());

            Ok(format!(
                "Successfully duplicated sheet as \"{title}\" (Sheet ID: {sheet_id})."
            ))
        },
    );
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CopySheetToArgs {
    source_spreadsheet_id: String,
    sheet_id: i64,
    destination_spreadsheet_id: String,
}

fn register_copy_sheet_to(registry: &mut ToolRegistry) {
    registry.add(
        "copySheetTo",
        "Copies a sheet (tab) from one spreadsheet to another spreadsheet. Use getSpreadsheetInfo to find the numeric sheet ID. The copied sheet will be appended to the destination spreadsheet.",
        json!({
            "type": "object",
            "properties": {
                "sourceSpreadsheetId": {
                    "type": "string",
                    "description": "The spreadsheet ID of the source file."
                },
                "sheetId": {
                    "type": "integer",
                    "description": "The numeric sheet ID to copy. Use getSpreadsheetInfo to find sheet IDs."
                },
                "destinationSpreadsheetId": {
                    "type": "string",
                    "description": "The spreadsheet ID of the destination file."
                }
            },
            "required": ["sourceSpreadsheetId", "sheetId", "destinationSpreadsheetId"],
            "additionalProperties": false
        }),
        |args, ctx| async move {
            let args: CopySheetToArgs = parse_args(args)?;
            let sheets = ctx.google.sheets();
            tracing::info!(
                "Copying sheet {} from {} to {}",
                args.sheet_id,
                args.source_spreadsheet_id,
                args.destination_spreadsheet_id
            );

            let props = sheets
                .sheets_copy_to(
                    &args.source_spreadsheet_id,
                    args.sheet_id,
                    &args.destination_spreadsheet_id,
                )
                .await
                .map_err(|e| ToolError::user(format!("Failed to copy sheet: {}", e.message)))?;

            let title = props.get("title").and_then(|v| v.as_str()).unwrap_or("");
            let sheet_id = props
                .get("sheetId")
                .and_then(|v| v.as_i64())
                .map(|n| n.to_string())
                .unwrap_or_else(|| "undefined".to_string());

            Ok(format!(
                "Successfully copied sheet to destination as \"{title}\" (Sheet ID: {sheet_id})."
            ))
        },
    );
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InsertRowsArgs {
    spreadsheet_id: String,
    #[serde(default)]
    sheet_name: Option<String>,
    start_row: i64,
    #[serde(default)]
    count: Option<i64>,
    #[serde(default)]
    inherit_from_before: Option<bool>,
}

fn register_insert_rows(registry: &mut ToolRegistry) {
    registry.add(
        "insertRows",
        "Inserts empty rows into a sheet, shifting existing rows down (like \"Insert rows above\" in the Sheets UI). Formulas and references to shifted cells are adjusted by Google Sheets automatically. Use this instead of rewriting a block of data when new rows are needed in the middle of a sheet.",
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
                    "description": "1-based row number where the first new row will be. The row currently at this position and everything below it moves down."
                },
                "count": {
                    "type": "integer",
                    "minimum": 1,
                    "default": 1,
                    "description": "Number of rows to insert. Defaults to 1."
                },
                "inheritFromBefore": {
                    "type": "boolean",
                    "description": "If true, new rows copy formatting from the row above; if false, from the row below. Defaults to true, or false when startRow is 1 (there is no row above)."
                }
            },
            "required": ["spreadsheetId", "startRow"]
        }),
        |args, ctx| async move {
            let args: InsertRowsArgs = parse_args(args)?;
            let count = args.count.unwrap_or(1);
            if args.start_row < 1 {
                return Err(ToolError::user("startRow must be at least 1."));
            }
            if count < 1 {
                return Err(ToolError::user("count must be at least 1."));
            }
            // The Sheets API takes 32-bit indices.
            if args.start_row.saturating_add(count) > i64::from(i32::MAX) {
                return Err(ToolError::user("startRow and count are too large."));
            }
            if args.start_row == 1 && args.inherit_from_before == Some(true) {
                return Err(ToolError::user(
                    "inheritFromBefore cannot be true when startRow is 1 (there is no row above).",
                ));
            }

            let sheets = ctx.google.sheets();
            tracing::info!(
                "Inserting {} row(s) at row {} in spreadsheet {}",
                count,
                args.start_row,
                args.spreadsheet_id
            );

            let sheet_id = sheets_helpers::resolve_sheet_id(
                &sheets,
                &args.spreadsheet_id,
                args.sheet_name.as_deref(),
            )
            .await?;

            let inherit_from_before = args.inherit_from_before.unwrap_or(args.start_row > 1);

            sheets
                .batch_update(
                    &args.spreadsheet_id,
                    &[json!({
                        "insertDimension": {
                            "range": {
                                "sheetId": sheet_id,
                                "dimension": "ROWS",
                                "startIndex": args.start_row - 1,
                                "endIndex": args.start_row - 1 + count
                            },
                            "inheritFromBefore": inherit_from_before
                        }
                    })],
                )
                .await
                .map_err(|e| ToolError::user(format!("Failed to insert rows: {}", e.message)))?;

            let last_row = args.start_row + count - 1;
            Ok(format!(
                "Successfully inserted {count} row(s) as rows {}–{last_row}. Rows previously at {} and below moved down by {count}.",
                args.start_row, args.start_row
            ))
        },
    );
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeleteRowsArgs {
    spreadsheet_id: String,
    #[serde(default)]
    sheet_name: Option<String>,
    start_row: i64,
    end_row: i64,
}

fn register_delete_rows(registry: &mut ToolRegistry) {
    registry.add(
        "deleteRows",
        "Deletes a range of rows from a sheet, shifting the rows below up (like \"Delete rows\" in the Sheets UI). Unlike clearRange, the rows themselves are removed, including their formatting. This cannot be undone through the API — read the range first if unsure.",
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
                    "description": "1-based first row to delete (inclusive)."
                },
                "endRow": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "1-based last row to delete (inclusive)."
                }
            },
            "required": ["spreadsheetId", "startRow", "endRow"]
        }),
        |args, ctx| async move {
            let args: DeleteRowsArgs = parse_args(args)?;
            if args.start_row < 1 || args.end_row < 1 {
                return Err(ToolError::user("startRow and endRow must be at least 1."));
            }
            if args.end_row < args.start_row {
                return Err(ToolError::user(
                    "endRow must be greater than or equal to startRow.",
                ));
            }

            let sheets = ctx.google.sheets();
            tracing::info!(
                "Deleting rows {}–{} in spreadsheet {}",
                args.start_row,
                args.end_row,
                args.spreadsheet_id
            );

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
                        "deleteDimension": {
                            "range": {
                                "sheetId": sheet_id,
                                "dimension": "ROWS",
                                "startIndex": args.start_row - 1,
                                "endIndex": args.end_row
                            }
                        }
                    })],
                )
                .await
                .map_err(|e| ToolError::user(format!("Failed to delete rows: {}", e.message)))?;

            let count = args.end_row - args.start_row + 1;
            Ok(format!(
                "Successfully deleted {count} row(s) ({}–{}). Rows below moved up by {count}.",
                args.start_row, args.end_row
            ))
        },
    );
}
