use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use regex::Regex;
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::{ToolError, ToolResult};
use crate::google::sheets::SheetsApi;
use crate::google::url_encode_segment;
use crate::mcp::ToolRegistry;
use crate::sheets_helpers;
use crate::types::spreadsheet_id_prop;

use super::comment_anchor::{
    a1_to_row_col, encode_uri_component, extract_comment_location, row_col_to_a1,
};
use super::{parse_args, validate_non_empty};

pub fn register(registry: &mut ToolRegistry) {
    register_create_sheets_comment(registry);
    register_create_sheets_cell_note(registry);
    register_list_sheets_comments(registry);
    register_get_sheets_comment(registry);
    register_reply_to_sheets_comment(registry);
    register_resolve_sheets_comment(registry);
    register_delete_sheets_comment(registry);
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateSheetsCommentArgs {
    spreadsheet_id: String,
    content: String,
    #[serde(default)]
    sheet_name: Option<String>,
    #[serde(default)]
    cell: Option<String>,
    #[serde(default)]
    range: Option<String>,
    #[serde(default)]
    include_cell_link: Option<bool>,
}

fn register_create_sheets_comment(registry: &mut ToolRegistry) {
    registry.add(
        "createSheetsComment",
        "Creates a new comment in a Google Spreadsheet. When you target a specific cell or range, a click-through link to that location is added to the comment body by default (includeCellLink), letting users jump to the cell. Note: the Drive API cannot natively anchor spreadsheet comments to a cell in the Sheets UI, so the comment itself appears under \"All comments\" — the click-through link is the supported way to navigate to the target.",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop(),
                "content": {
                    "type": "string",
                    "minLength": 1,
                    "description": "The text content of the comment."
                },
                "sheetName": {
                    "type": "string",
                    "description": "Optional sheet/tab name for cell or range anchors that do not already include a sheet prefix."
                },
                "cell": {
                    "type": "string",
                    "description": "Optional target cell in A1 notation (for example \"B3\" or \"Sheet1!B3\"). Used to quote the cell content and build a click-through link to that cell."
                },
                "range": {
                    "type": "string",
                    "description": "Optional target range in A1 notation (for example \"B3:D5\" or \"Sheet1!B3:D5\"). The click-through link targets the full range."
                },
                "includeCellLink": {
                    "type": "boolean",
                    "default": true,
                    "description": "When a cell or range is given, appends a direct Google Sheets click-through URL (with gid and range) to the comment content so users can jump to the target cell/range. Defaults to true because the Drive API cannot natively anchor spreadsheet comments in the Sheets UI. Has no effect when no cell/range is provided."
                }
            },
            "required": ["spreadsheetId", "content"]
        }),
        |args, ctx| async move {
            let args: CreateSheetsCommentArgs = parse_args(args)?;
            validate_non_empty(&args.content, "content")?;

            let has_cell = args.cell.as_deref().is_some_and(|s| !s.is_empty());
            let has_range = args.range.as_deref().is_some_and(|s| !s.is_empty());
            if has_cell && has_range {
                return Err(ToolError::user("Provide either cell or range, not both."));
            }
            let target_ref = if has_cell {
                args.cell.as_deref()
            } else if has_range {
                args.range.as_deref()
            } else {
                None
            };
            if let Some(target) = target_ref {
                let has_sheet_name = args.sheet_name.as_deref().is_some_and(|s| !s.is_empty());
                if !has_sheet_name && !target.contains('!') {
                    return Err(ToolError::user(
                        "sheetName is required when cell or range does not include a sheet prefix.",
                    ));
                }
            }

            let include_cell_link = args.include_cell_link.unwrap_or(true);
            tracing::info!("Creating spreadsheet comment in {}", args.spreadsheet_id);

            let drive = ctx.google.drive();
            let sheets = ctx.google.sheets();

            let mut quoted_text: Option<String> = None;
            let mut location_label: Option<String> = None;
            let mut cell_url: Option<String> = None;

            if let Some(target) = target_ref {
                let (parsed_sheet_name, parsed_a1_range) =
                    parse_comment_location(target, args.sheet_name.as_deref())?;
                let sheet_id = resolve_comment_sheet_id(
                    &sheets,
                    &args.spreadsheet_id,
                    &parsed_sheet_name,
                )
                .await?;

                let quoted_range = format!(
                    "{}!{}",
                    quote_sheet_name(&parsed_sheet_name),
                    parsed_a1_range
                );
                quoted_text =
                    read_range_text(&sheets, &args.spreadsheet_id, &quoted_range).await?;
                location_label = Some(format!("{parsed_sheet_name}!{parsed_a1_range}"));
                cell_url = Some(build_cell_url(
                    &args.spreadsheet_id,
                    sheet_id,
                    &parsed_a1_range,
                ));
            }

            let final_content = match (include_cell_link, &cell_url, &location_label) {
                (true, Some(url), Some(label)) => {
                    format!("{}\n\n→ {label}: {url}", args.content)
                }
                _ => args.content.clone(),
            };

            let mut body = json!({ "content": final_content });
            if let Some(ref q) = quoted_text {
                body["quotedFileContent"] = json!({
                    "value": q,
                    "mimeType": "text/plain"
                });
            }

            let response = drive
                .comments_create(
                    &args.spreadsheet_id,
                    &[("fields", "id,quotedFileContent,createdTime".to_string())],
                    &body,
                )
                .await
                .map_err(|e| {
                    ToolError::user(format!("Failed to create spreadsheet comment: {}", e.message))
                })?;

            let comment_id = response
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("undefined");

            let link_note = match (include_cell_link, &cell_url, &location_label) {
                (true, Some(_), Some(label)) => format!(
                    " A click-through link to {label} was added to the comment body so users can jump to the target cell."
                ),
                (_, _, Some(label)) => format!(" Target location: {label}."),
                _ => String::new(),
            };

            Ok(format!(
                "Comment added successfully. Comment ID: {comment_id}.{link_note} Note: the Drive API cannot natively anchor spreadsheet comments to a cell in the Sheets UI; use the click-through link to navigate to the location."
            ))
        },
    );
}

fn build_cell_url(spreadsheet_id: &str, sheet_id: i64, a1_range: &str) -> String {
    format!(
        "https://docs.google.com/spreadsheets/d/{spreadsheet_id}/edit#gid={sheet_id}&range={}",
        encode_uri_component(a1_range)
    )
}

fn parse_comment_location(
    value: &str,
    fallback_sheet_name: Option<&str>,
) -> ToolResult<(String, String)> {
    let (raw_sheet_name, a1_range) = match value.rfind('!') {
        Some(idx) => (Some(unquote_sheet_name(&value[..idx])), &value[idx + 1..]),
        None => (fallback_sheet_name.map(ToString::to_string), value),
    };

    let sheet_name = raw_sheet_name.filter(|s| !s.is_empty()).ok_or_else(|| {
        ToolError::user("Could not determine the target sheet name for the spreadsheet comment.")
    })?;

    let start_cell = a1_range.split(':').next().unwrap_or("");
    validate_a1_cell(start_cell)?;

    Ok((sheet_name, a1_range.to_string()))
}

fn validate_a1_cell(a1: &str) -> ToolResult<()> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^([A-Za-z]+)(\d+)$").unwrap());
    if !re.is_match(a1.trim()) {
        return Err(ToolError::user(format!("Invalid A1 cell reference: {a1}")));
    }
    Ok(())
}

fn unquote_sheet_name(sheet_name: &str) -> String {
    let trimmed = sheet_name.trim();
    if trimmed.starts_with('\'') && trimmed.ends_with('\'') && trimmed.len() >= 2 {
        return trimmed[1..trimmed.len() - 1].replace("''", "'");
    }
    trimmed.to_string()
}

fn quote_sheet_name(sheet_name: &str) -> String {
    format!("'{}'", sheet_name.replace('\'', "''"))
}

async fn resolve_comment_sheet_id(
    sheets: &SheetsApi,
    spreadsheet_id: &str,
    sheet_name: &str,
) -> ToolResult<i64> {
    let response = sheets
        .get(
            spreadsheet_id,
            &[("fields", "sheets.properties(sheetId,title)".to_string())],
        )
        .await
        .map_err(|e| {
            ToolError::user(format!(
                "Failed to create spreadsheet comment: {}",
                e.message
            ))
        })?;

    if let Some(sheet_list) = response.get("sheets").and_then(|v| v.as_array()) {
        for sheet in sheet_list {
            if let Some(props) = sheet.get("properties")
                && props.get("title").and_then(|v| v.as_str()) == Some(sheet_name)
                && let Some(id) = props.get("sheetId").and_then(|v| v.as_i64())
            {
                return Ok(id);
            }
        }
    }

    Err(ToolError::user(format!(
        "Sheet \"{sheet_name}\" was not found in spreadsheet {spreadsheet_id}."
    )))
}

fn cell_value_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".to_string(),
        other => other.to_string(),
    }
}

async fn read_range_text(
    sheets: &SheetsApi,
    spreadsheet_id: &str,
    range: &str,
) -> ToolResult<Option<String>> {
    let response = sheets
        .values_get(
            spreadsheet_id,
            range,
            &[("valueRenderOption", "FORMATTED_VALUE".to_string())],
        )
        .await
        .map_err(|e| {
            ToolError::user(format!(
                "Failed to create spreadsheet comment: {}",
                e.message
            ))
        })?;

    let Some(values) = response.get("values").and_then(|v| v.as_array()) else {
        return Ok(None);
    };
    if values.is_empty() {
        return Ok(None);
    }

    let lines: Vec<String> = values
        .iter()
        .filter_map(|row| row.as_array())
        .map(|row| {
            row.iter()
                .map(cell_value_to_string)
                .collect::<Vec<_>>()
                .join("\t")
                .trim_end()
                .to_string()
        })
        .filter(|line| !line.is_empty())
        .collect();

    if lines.is_empty() {
        Ok(None)
    } else {
        Ok(Some(lines.join("\n")))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateSheetsCellNoteArgs {
    spreadsheet_id: String,
    range: String,
    content: String,
}

fn register_create_sheets_cell_note(registry: &mut ToolRegistry) {
    registry.add(
        "createSheetsCellNote",
        "Creates or replaces a native Google Sheets cell note on a cell or range. Use this when the review text must be attached to a specific cell in the Sheets UI. This is a cell note, not a threaded Drive comment.",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop(),
                "range": {
                    "type": "string",
                    "description": "A1 notation cell or range to attach the note to, e.g. \"Sheet1!F94\" or \"F94\"."
                },
                "content": {
                    "type": "string",
                    "minLength": 1,
                    "description": "The note content to attach to the target cell/range."
                }
            },
            "required": ["spreadsheetId", "range", "content"]
        }),
        |args, ctx| async move {
            let args: CreateSheetsCellNoteArgs = parse_args(args)?;
            validate_non_empty(&args.content, "content")?;
            let sheets = ctx.google.sheets();
            tracing::info!(
                "Creating native cell note on {} in {}",
                args.range,
                args.spreadsheet_id
            );

            sheets_helpers::set_cell_note(
                &sheets,
                &args.spreadsheet_id,
                &args.range,
                Some(&args.content),
            )
            .await?;

            Ok(format!(
                "Cell note added successfully to range \"{}\".",
                args.range
            ))
        },
    );
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListSheetsCommentsArgs {
    spreadsheet_id: String,
    #[serde(default)]
    sheet_name: Option<String>,
    #[serde(default)]
    row: Option<i64>,
    #[serde(default)]
    rows: Option<Vec<i64>>,
    #[serde(default)]
    cell: Option<String>,
    #[serde(default)]
    range: Option<String>,
    #[serde(default)]
    include_resolved: Option<bool>,
}

struct A1RangeBounds {
    start_row: i64,
    end_row: i64,
    start_col: i64,
    end_col: i64,
}

fn parse_a1_range_bounds(range: &str) -> A1RangeBounds {
    static COL_ONLY: OnceLock<Regex> = OnceLock::new();
    static ROW_ONLY: OnceLock<Regex> = OnceLock::new();
    let col_only = COL_ONLY.get_or_init(|| Regex::new(r"^[A-Za-z]+$").unwrap());
    let row_only = ROW_ONLY.get_or_init(|| Regex::new(r"^\d+$").unwrap());

    let stripped = match range.find('!') {
        Some(idx) => &range[idx + 1..],
        None => range,
    };
    let parts: Vec<&str> = stripped.split(':').collect();

    let parse_corner = |s: &str| -> (Option<i64>, Option<i64>) {
        if col_only.is_match(s) {
            let upper = s.to_ascii_uppercase();
            let mut c: i64 = 0;
            for b in upper.bytes() {
                c = c.saturating_mul(26).saturating_add((b - b'A' + 1) as i64);
            }
            return (None, Some(c - 1));
        }
        if row_only.is_match(s)
            && let Ok(r) = s.parse::<i64>()
        {
            return (Some(r - 1), None);
        }
        match a1_to_row_col(s) {
            Some((r, c)) => (Some(r), Some(c)),
            None => (None, None),
        }
    };

    if parts.len() == 1 {
        let (r, c) = parse_corner(parts[0]);
        return A1RangeBounds {
            start_row: r.unwrap_or(0),
            end_row: r.unwrap_or(999_999),
            start_col: c.unwrap_or(0),
            end_col: c.unwrap_or(999_999),
        };
    }

    let (sr, sc) = parse_corner(parts[0]);
    let (er, ec) = parse_corner(parts[1]);
    A1RangeBounds {
        start_row: sr.unwrap_or(0),
        end_row: er.unwrap_or(999_999),
        start_col: sc.unwrap_or(0),
        end_col: ec.unwrap_or(999_999),
    }
}

fn register_list_sheets_comments(registry: &mut ToolRegistry) {
    registry.add(
        "listSheetsComments",
        "Lists all comments in a Google Spreadsheet. Filter by sheet name, specific row(s), specific cell, or a cell range. Returns comment IDs needed for getSheetsComment, replyToSheetsComment, resolveSheetsComment, or deleteSheetsComment.",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop(),
                "sheetName": {
                    "type": "string",
                    "description": "Optional: filter comments to only this sheet/tab name."
                },
                "row": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "Optional: filter to comments on this specific row number (1-based, e.g., 5 for row 5)."
                },
                "rows": {
                    "type": "array",
                    "items": { "type": "integer", "minimum": 1 },
                    "description": "Optional: filter to comments on any of these row numbers (1-based, e.g., [3, 5, 12]). Ignored if \"row\" is set."
                },
                "cell": {
                    "type": "string",
                    "description": "Optional: filter to comments on this specific cell in A1 notation (e.g., \"B3\"). Overrides row/rows filters."
                },
                "range": {
                    "type": "string",
                    "description": "Optional: filter to comments within this A1 range (e.g., \"A1:D10\", \"B:B\" for entire column B). Overrides row/rows/cell filters."
                },
                "includeResolved": {
                    "type": "boolean",
                    "default": false,
                    "description": "If true, include resolved comments. Defaults to false."
                }
            },
            "required": ["spreadsheetId"],
            "additionalProperties": false
        }),
        |args, ctx| async move {
            let args: ListSheetsCommentsArgs = parse_args(args)?;
            if let Some(r) = args.row
                && r < 1
            {
                return Err(ToolError::user("row must be at least 1."));
            }
            if let Some(ref rs) = args.rows
                && rs.iter().any(|&r| r < 1)
            {
                return Err(ToolError::user("All entries in rows must be at least 1."));
            }

            let include_resolved = args.include_resolved.unwrap_or(false);
            tracing::info!("Listing comments for spreadsheet {}", args.spreadsheet_id);

            let drive = ctx.google.drive();
            let mut comments: Vec<Value> = Vec::new();
            let mut page_token: Option<String> = None;

            loop {
                let mut query = vec![
                    (
                        "fields",
                        "comments(id,content,anchor,quotedFileContent,author,createdTime,modifiedTime,resolved,replies(id,content,author,createdTime)),nextPageToken"
                            .to_string(),
                    ),
                    ("pageSize", "100".to_string()),
                ];
                if let Some(ref token) = page_token {
                    query.push(("pageToken", token.clone()));
                }

                let response = drive
                    .comments_list(&args.spreadsheet_id, &query)
                    .await
                    .map_err(|e| {
                        ToolError::user(format!(
                            "Failed to list spreadsheet comments: {}",
                            e.message
                        ))
                    })?;

                if let Some(batch) = response.get("comments").and_then(|v| v.as_array()) {
                    comments.extend(batch.iter().cloned());
                }

                page_token = response
                    .get("nextPageToken")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                if page_token.is_none() {
                    break;
                }
            }

            let mut sheet_gid_map: HashMap<i64, String> = HashMap::new();
            let need_sheet_meta = args.sheet_name.is_some()
                || args.row.is_some()
                || args.rows.is_some()
                || args.cell.is_some()
                || args.range.is_some();

            if need_sheet_meta {
                let sheets = ctx.google.sheets();
                let meta = sheets
                    .get(
                        &args.spreadsheet_id,
                        &[("fields", "sheets.properties".to_string())],
                    )
                    .await
                    .map_err(|e| {
                        ToolError::user(format!(
                            "Failed to list spreadsheet comments: {}",
                            e.message
                        ))
                    })?;
                if let Some(sheet_list) = meta.get("sheets").and_then(|v| v.as_array()) {
                    for sheet in sheet_list {
                        if let Some(props) = sheet.get("properties")
                            && let (Some(sid), Some(title)) = (
                                props.get("sheetId").and_then(|v| v.as_i64()),
                                props.get("title").and_then(|v| v.as_str()),
                            )
                            && !title.is_empty()
                        {
                            sheet_gid_map.insert(sid, title.to_string());
                        }
                    }
                }
            }

            let range_filter = args
                .range
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(parse_a1_range_bounds);
            let cell_filter = args
                .cell
                .as_deref()
                .filter(|s| !s.is_empty())
                .and_then(a1_to_row_col);
            let row_set: Option<HashSet<i64>> = if let Some(r) = args.row {
                let mut set = HashSet::new();
                set.insert(r - 1);
                Some(set)
            } else {
                args.rows
                    .as_ref()
                    .map(|rs| rs.iter().map(|&r| r - 1).collect())
            };

            let result: Vec<Value> = comments
                .iter()
                .filter(|c| {
                    let resolved = c.get("resolved").and_then(|v| v.as_bool()).unwrap_or(false);
                    if !include_resolved && resolved {
                        return false;
                    }
                    let cell_info = extract_comment_location(
                        c.get("anchor").and_then(|v| v.as_str()),
                        c.get("content").and_then(|v| v.as_str()),
                    );

                    if let (Some(filter_sheet), Some(info)) =
                        (args.sheet_name.as_deref(), cell_info)
                        && !filter_sheet.is_empty()
                        && let Some(resolved_name) = sheet_gid_map.get(&info.sheet_id)
                        && resolved_name != filter_sheet
                    {
                        return false;
                    }

                    let Some(info) = cell_info else {
                        return range_filter.is_none()
                            && cell_filter.is_none()
                            && row_set.is_none();
                    };

                    if let Some(ref rf) = range_filter {
                        return info.row >= rf.start_row
                            && info.row <= rf.end_row
                            && info.col >= rf.start_col
                            && info.col <= rf.end_col;
                    }
                    if let Some((cf_row, cf_col)) = cell_filter {
                        return info.row == cf_row && info.col == cf_col;
                    }
                    if let Some(ref rs) = row_set {
                        return rs.contains(&info.row);
                    }
                    true
                })
                .map(|comment| {
                    let cell_info = extract_comment_location(
                        comment.get("anchor").and_then(|v| v.as_str()),
                        comment.get("content").and_then(|v| v.as_str()),
                    );
                    let cell_ref = cell_info.map(|info| row_col_to_a1(info.row, info.col));
                    let sheet_title = cell_info.and_then(|info| {
                        if !sheet_gid_map.is_empty() {
                            sheet_gid_map.get(&info.sheet_id).cloned()
                        } else {
                            None
                        }
                    });
                    let author = comment
                        .get("author")
                        .and_then(|a| a.get("displayName"))
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty());
                    let quoted_text = comment
                        .get("quotedFileContent")
                        .and_then(|q| q.get("value"))
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty());
                    let reply_count = comment
                        .get("replies")
                        .and_then(|v| v.as_array())
                        .map(|a| a.len())
                        .unwrap_or(0);

                    json!({
                        "id": comment.get("id").cloned().unwrap_or(Value::Null),
                        "author": author,
                        "content": comment.get("content").cloned().unwrap_or(Value::Null),
                        "cell": cell_ref,
                        "sheetName": sheet_title,
                        "quotedText": quoted_text,
                        "resolved": comment.get("resolved").and_then(|v| v.as_bool()).unwrap_or(false),
                        "createdTime": comment.get("createdTime").cloned().unwrap_or(Value::Null),
                        "modifiedTime": comment.get("modifiedTime").cloned().unwrap_or(Value::Null),
                        "replyCount": reply_count
                    })
                })
                .collect();

            let total = result.len();
            Ok(serde_json::to_string_pretty(&json!({
                "comments": result,
                "total": total
            }))
            .unwrap_or_default())
        },
    );
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GetSheetsCommentArgs {
    spreadsheet_id: String,
    comment_id: String,
}

fn register_get_sheets_comment(registry: &mut ToolRegistry) {
    registry.add(
        "getSheetsComment",
        "Gets a specific comment and its full reply thread from a Google Spreadsheet. Use listSheetsComments first to find the comment ID.",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop(),
                "commentId": {
                    "type": "string",
                    "description": "The ID of the comment to retrieve."
                }
            },
            "required": ["spreadsheetId", "commentId"],
            "additionalProperties": false
        }),
        |args, ctx| async move {
            let args: GetSheetsCommentArgs = parse_args(args)?;
            tracing::info!(
                "Getting comment {} from spreadsheet {}",
                args.comment_id,
                args.spreadsheet_id
            );

            let drive = ctx.google.drive();
            let comment = drive
                .comments_get(
                    &args.spreadsheet_id,
                    &args.comment_id,
                    &[(
                        "fields",
                        "id,content,anchor,quotedFileContent,author,createdTime,modifiedTime,resolved,replies(id,content,author,createdTime)"
                            .to_string(),
                    )],
                )
                .await
                .map_err(|e| ToolError::user(format!("Failed to get comment: {}", e.message)))?;

            let cell_info = extract_comment_location(
                comment.get("anchor").and_then(|v| v.as_str()),
                comment.get("content").and_then(|v| v.as_str()),
            );
            let cell = cell_info.map(|info| row_col_to_a1(info.row, info.col));
            let author = comment
                .get("author")
                .and_then(|a| a.get("displayName"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty());
            let quoted_text = comment
                .get("quotedFileContent")
                .and_then(|q| q.get("value"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty());

            let replies: Vec<Value> = comment
                .get("replies")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .map(|r| {
                            let r_author = r
                                .get("author")
                                .and_then(|a| a.get("displayName"))
                                .and_then(|v| v.as_str())
                                .filter(|s| !s.is_empty());
                            json!({
                                "id": r.get("id").cloned().unwrap_or(Value::Null),
                                "author": r_author,
                                "content": r.get("content").cloned().unwrap_or(Value::Null),
                                "createdTime": r.get("createdTime").cloned().unwrap_or(Value::Null),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();

            Ok(serde_json::to_string_pretty(&json!({
                "id": comment.get("id").cloned().unwrap_or(Value::Null),
                "author": author,
                "content": comment.get("content").cloned().unwrap_or(Value::Null),
                "cell": cell,
                "quotedText": quoted_text,
                "resolved": comment.get("resolved").and_then(|v| v.as_bool()).unwrap_or(false),
                "createdTime": comment.get("createdTime").cloned().unwrap_or(Value::Null),
                "modifiedTime": comment.get("modifiedTime").cloned().unwrap_or(Value::Null),
                "replies": replies
            }))
            .unwrap_or_default())
        },
    );
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReplyToSheetsCommentArgs {
    spreadsheet_id: String,
    comment_id: String,
    content: String,
}

fn register_reply_to_sheets_comment(registry: &mut ToolRegistry) {
    registry.add(
        "replyToSheetsComment",
        "Adds a reply to an existing comment thread in a Google Spreadsheet. Use listSheetsComments or getSheetsComment to find the comment ID.",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop(),
                "commentId": {
                    "type": "string",
                    "description": "The ID of the comment to reply to."
                },
                "content": {
                    "type": "string",
                    "minLength": 1,
                    "description": "The text content of the reply."
                }
            },
            "required": ["spreadsheetId", "commentId", "content"],
            "additionalProperties": false
        }),
        |args, ctx| async move {
            let args: ReplyToSheetsCommentArgs = parse_args(args)?;
            validate_non_empty(&args.content, "content")?;
            tracing::info!(
                "Adding reply to comment {} in spreadsheet {}",
                args.comment_id,
                args.spreadsheet_id
            );

            let drive = ctx.google.drive();
            let response = drive
                .replies_create(
                    &args.spreadsheet_id,
                    &args.comment_id,
                    &[("fields", "id,content,author,createdTime".to_string())],
                    &json!({ "content": args.content }),
                )
                .await
                .map_err(|e| ToolError::user(format!("Failed to add reply: {}", e.message)))?;

            let reply_id = response
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("undefined");

            Ok(format!("Reply added successfully. Reply ID: {reply_id}"))
        },
    );
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ResolveSheetsCommentArgs {
    spreadsheet_id: String,
    comment_id: String,
}

fn register_resolve_sheets_comment(registry: &mut ToolRegistry) {
    registry.add(
        "resolveSheetsComment",
        "Marks a comment as resolved in a Google Spreadsheet. Note: resolved status may not persist in the Sheets UI due to a Drive API limitation.",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop(),
                "commentId": {
                    "type": "string",
                    "description": "The ID of the comment to resolve."
                }
            },
            "required": ["spreadsheetId", "commentId"],
            "additionalProperties": false
        }),
        |args, ctx| async move {
            let args: ResolveSheetsCommentArgs = parse_args(args)?;
            tracing::info!(
                "Resolving comment {} in spreadsheet {}",
                args.comment_id,
                args.spreadsheet_id
            );

            let drive = ctx.google.drive();
            let current = drive
                .comments_get(
                    &args.spreadsheet_id,
                    &args.comment_id,
                    &[("fields", "content".to_string())],
                )
                .await
                .map_err(|e| {
                    ToolError::user(format!("Failed to resolve comment: {}", e.message))
                })?;

            let update_url = format!(
                "{}/drive/v3/files/{}/comments/{}",
                ctx.google.endpoints.drive,
                url_encode_segment(&args.spreadsheet_id),
                url_encode_segment(&args.comment_id),
            );
            let mut patch_body = json!({ "resolved": true });
            if let Some(content) = current.get("content") {
                patch_body["content"] = content.clone();
            }
            ctx.google
                .request_json(
                    Method::PATCH,
                    &update_url,
                    &[("fields", "id,resolved".to_string())],
                    Some(&patch_body),
                )
                .await
                .map_err(|e| {
                    ToolError::user(format!("Failed to resolve comment: {}", e.message))
                })?;

            let verify = drive
                .comments_get(
                    &args.spreadsheet_id,
                    &args.comment_id,
                    &[("fields", "resolved".to_string())],
                )
                .await
                .map_err(|e| {
                    ToolError::user(format!("Failed to resolve comment: {}", e.message))
                })?;

            if verify.get("resolved").and_then(|v| v.as_bool()) == Some(true) {
                Ok(format!(
                    "Comment {} has been marked as resolved.",
                    args.comment_id
                ))
            } else {
                Ok(format!(
                    "Attempted to resolve comment {}, but the resolved status may not persist in the Sheets UI due to API limitations. The comment can be resolved manually in the Google Sheets interface.",
                    args.comment_id
                ))
            }
        },
    );
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DeleteSheetsCommentArgs {
    spreadsheet_id: String,
    comment_id: String,
}

fn register_delete_sheets_comment(registry: &mut ToolRegistry) {
    registry.add(
        "deleteSheetsComment",
        "Permanently deletes a comment and all its replies from a Google Spreadsheet.",
        json!({
            "type": "object",
            "properties": {
                "spreadsheetId": spreadsheet_id_prop(),
                "commentId": {
                    "type": "string",
                    "description": "The ID of the comment to delete."
                }
            },
            "required": ["spreadsheetId", "commentId"],
            "additionalProperties": false
        }),
        |args, ctx| async move {
            let args: DeleteSheetsCommentArgs = parse_args(args)?;
            tracing::info!(
                "Deleting comment {} from spreadsheet {}",
                args.comment_id,
                args.spreadsheet_id
            );

            let drive = ctx.google.drive();
            drive
                .comments_delete(&args.spreadsheet_id, &args.comment_id)
                .await
                .map_err(|e| ToolError::user(format!("Failed to delete comment: {}", e.message)))?;

            Ok(format!("Comment {} has been deleted.", args.comment_id))
        },
    );
}
