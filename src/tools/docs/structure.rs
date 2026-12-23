use serde_json::{Value, json};

use crate::docs_helpers::{
    BatchUpdateOptions, HEADING_BODY_FIELDS, SMART_CHIP_BODY_FIELDS,
    TABLE_CONTENT_BASIC_BODY_FIELDS, TABLE_CONTENT_INDEXED_BODY_FIELDS, TableCellStyleArgs,
    build_delete_table_row_request, build_document_get_fields, build_insert_table_row_request,
    build_pin_table_header_rows_request, build_table_cell_style_request,
    build_table_column_width_request, build_table_row_style_request,
    build_update_text_style_request, create_table, execute_batch_update,
    execute_batch_update_with_splitting, get_document_tab, insert_drive_image,
    insert_image_via_apps_script, insert_inline_image, load_local_image, upload_image_to_drive,
    utf16_len,
};
use crate::error::{ToolError, ToolResult};
use crate::google::docs::DocumentGetOptions;
use crate::mcp::{ToolContext, ToolRegistry};
use crate::tools::docs::structure_helpers::{
    extract_document_tables, extract_smart_chips, extract_table_snapshot, find_headings,
    get_table_by_id, replace_table_row_data,
};
use crate::types::{TextStyleArgs, document_id_prop};

const CLONE_TABLE_SOURCE_BODY_FIELDS: &str = "body(content(startIndex,endIndex,table(rows,columns,tableStyle(tableColumnProperties(width,widthType)),tableRows(startIndex,endIndex,tableRowStyle(minRowHeight,preventOverflow,tableHeader),tableCells(startIndex,endIndex,tableCellStyle(backgroundColor,borderTop(color,width,dashStyle),borderBottom(color,width,dashStyle),borderLeft(color,width,dashStyle),borderRight(color,width,dashStyle),contentAlignment,paddingTop,paddingBottom,paddingLeft,paddingRight,rowSpan,columnSpan),content(paragraph(elements(startIndex,endIndex,textRun(content,textStyle(bold))))))))))";
const CLONE_TABLE_TARGET_BODY_FIELDS: &str = "body(content(startIndex,endIndex,table(rows,columns,tableRows(tableCells(startIndex,endIndex,content(paragraph(elements(startIndex,endIndex,textRun(content)))))))))";

pub fn register(registry: &mut ToolRegistry) {
    register_insert_table(registry);
    register_insert_table_with_data(registry);
    register_insert_page_break(registry);
    register_insert_section_break(registry);
    register_update_section_style(registry);
    register_insert_image(registry);
    register_insert_date_chip(registry);
    register_insert_person(registry);
    register_insert_rich_link(registry);
    register_list_smart_chips(registry);
    register_clone_table(registry);
    register_list_document_tables(registry);
    register_get_table_structure(registry);
    register_find_sections_by_heading(registry);
    register_replace_table_row_data(registry);
    register_append_table_rows(registry);
    register_delete_table_rows(registry);
}

fn req_str<'a>(args: &'a Value, key: &str) -> ToolResult<&'a str> {
    args.get(key)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ToolError::user(format!("Missing required string parameter: {key}")))
}

pub fn build_insert_table_with_data_requests(
    data: &[Vec<String>],
    index: i64,
    has_header_row: bool,
    tab_id: Option<&str>,
) -> ToolResult<Vec<Value>> {
    let num_rows = data.len() as i64;
    let num_cols = data.iter().map(|r| r.len()).max().unwrap_or(0) as i64;
    if num_rows == 0 || num_cols == 0 {
        return Err(ToolError::user(
            "Table data must contain at least one non-empty row with at least one cell.",
        ));
    }
    // The Docs API takes 32-bit indices.
    if index > i64::from(i32::MAX) {
        return Err(ToolError::user(format!("index is too large: {index}")));
    }

    let mut insert_reqs = Vec::new();
    let mut format_reqs = Vec::new();

    let mut loc = json!({ "index": index });
    if let Some(tid) = tab_id {
        loc["tabId"] = json!(tid);
    }
    insert_reqs.push(json!({
        "insertTable": { "location": loc, "rows": num_rows, "columns": num_cols }
    }));

    let mut cumulative_u16 = 0i64;
    for (r, row) in data.iter().enumerate() {
        for c in 0..(num_cols as usize) {
            let cell_text = row.get(c).map(String::as_str).unwrap_or("");
            if cell_text.is_empty() {
                continue;
            }
            let base_idx = index + 4 + (r as i64) * (1 + 2 * num_cols) + 2 * (c as i64);
            let adjusted = base_idx + cumulative_u16;
            let mut cloc = json!({ "index": adjusted });
            if let Some(tid) = tab_id {
                cloc["tabId"] = json!(tid);
            }
            insert_reqs.push(json!({ "insertText": { "location": cloc, "text": cell_text } }));

            let len_u16 = utf16_len(cell_text);
            if has_header_row && r == 0 {
                let st = TextStyleArgs {
                    bold: Some(true),
                    ..Default::default()
                };
                if let Some(built) =
                    build_update_text_style_request(adjusted, adjusted + len_u16, &st, tab_id)?
                {
                    format_reqs.push(built.request);
                }
            }
            cumulative_u16 += len_u16;
        }
    }

    insert_reqs.extend(format_reqs);
    Ok(insert_reqs)
}

fn register_insert_table(registry: &mut ToolRegistry) {
    registry.add(
        "insertTable",
        "Inserts an empty table with the specified number of rows and columns at a character index in the document.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "rows": { "type": "integer", "minimum": 1, "description": "Number of rows for the new table." },
                "columns": { "type": "integer", "minimum": 1, "description": "Number of columns for the new table." },
                "index": { "type": "integer", "minimum": 1, "description": "1-based character index within the document body." },
                "tabId": { "type": "string", "description": "Optional tab ID." }
            },
            "required": ["documentId", "rows", "columns", "index"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let rows = args.get("rows").and_then(|v| v.as_i64()).unwrap_or(0);
            let columns = args.get("columns").and_then(|v| v.as_i64()).unwrap_or(0);
            let index = args.get("index").and_then(|v| v.as_i64()).unwrap_or(0);
            if index < 1 {
                return Err(ToolError::user("index must be >= 1"));
            }
            let tab_id = args.get("tabId").and_then(|v| v.as_str());
            let docs = ctx.google().docs();
            if let Some(tid) = tab_id {
                get_document_tab(&docs, &doc_id, tid, "documentTab(body(content(endIndex)))").await?;
            }
            create_table(&docs, &doc_id, rows, columns, index, tab_id).await?;
            Ok(format!(
                "Successfully inserted a {rows}x{columns} table at index {index}{}.",
                tab_id.map(|t| format!(" in tab {t}")).unwrap_or_default()
            ))
        },
    );
}

fn register_insert_table_with_data(registry: &mut ToolRegistry) {
    registry.add(
        "insertTableWithData",
        "Inserts a table pre-populated with data at a specific index in the document. All cell content is inserted in a single operation. Optionally bolds the first row as a header. Ragged rows are padded with empty cells to match the widest row.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "data": {
                    "type": "array",
                    "items": { "type": "array", "items": { "type": "string" }, "maxItems": 50 },
                    "minItems": 1,
                    "maxItems": 200,
                    "description": "A 2D array of strings representing the table contents."
                },
                "index": { "type": "integer", "minimum": 1, "description": "1-based character index." },
                "hasHeaderRow": { "type": "boolean", "default": false, "description": "If true, bolds the first row." },
                "tabId": { "type": "string", "description": "Optional tab ID." }
            },
            "required": ["documentId", "data", "index"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let data: Vec<Vec<String>> = serde_json::from_value(
                args.get("data").cloned().unwrap_or(Value::Null),
            )
            .map_err(|e| ToolError::user(format!("Invalid data array: {e}")))?;
            let index = args.get("index").and_then(|v| v.as_i64()).filter(|&i| i >= 1).ok_or_else(|| ToolError::user("index must be >= 1"))?;
            let has_header = args.get("hasHeaderRow").and_then(|v| v.as_bool()).unwrap_or(false);
            let tab_id = args.get("tabId").and_then(|v| v.as_str());

            let num_rows = data.len();
            let num_cols = data.iter().map(|r| r.len()).max().unwrap_or(0);
            let docs = ctx.google().docs();
            if let Some(tid) = tab_id {
                get_document_tab(&docs, &doc_id, tid, "documentTab(body(content(endIndex)))").await?;
            }

            let reqs = build_insert_table_with_data_requests(&data, index, has_header, tab_id)?;
            let meta = execute_batch_update_with_splitting(&docs, &doc_id, &reqs, BatchUpdateOptions::default()).await?;

            Ok(format!(
                "Successfully inserted a {num_rows}x{num_cols} table with data at index {index}{}. {}({} requests in {} API calls, {}ms)",
                tab_id.map(|t| format!(" in tab {t}")).unwrap_or_default(),
                if has_header { "Header row bolded. " } else { "" },
                meta.total_requests,
                meta.total_api_calls,
                meta.total_elapsed_ms
            ))
        },
    );
}

fn register_insert_page_break(registry: &mut ToolRegistry) {
    registry.add(
        "insertPageBreak",
        "Inserts a page break at a character index in the document.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "index": { "type": "integer", "minimum": 1, "description": "1-based character index." },
                "tabId": { "type": "string", "description": "Optional tab ID." }
            },
            "required": ["documentId", "index"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let index = args.get("index").and_then(|v| v.as_i64()).filter(|&i| i >= 1).ok_or_else(|| ToolError::user("index must be >= 1"))?;
            let tab_id = args.get("tabId").and_then(|v| v.as_str());
            let docs = ctx.google().docs();
            if let Some(tid) = tab_id {
                get_document_tab(&docs, &doc_id, tid, "documentTab(body(content(endIndex)))").await?;
            }
            let mut loc = json!({ "index": index });
            if let Some(tid) = tab_id {
                loc["tabId"] = json!(tid);
            }
            execute_batch_update(&docs, &doc_id, &[json!({ "insertPageBreak": { "location": loc } })], BatchUpdateOptions::default()).await?;
            Ok(format!(
                "Successfully inserted page break at index {index}{}.",
                tab_id.map(|t| format!(" in tab {t}")).unwrap_or_default()
            ))
        },
    );
}

fn register_insert_section_break(registry: &mut ToolRegistry) {
    registry.add(
        "insertSectionBreak",
        "Inserts a section break at a character index in the document. Use sectionType=\"NEXT_PAGE\" for a new page (e.g. mixing portrait and landscape) or \"CONTINUOUS\" for inline.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "index": { "type": "integer", "minimum": 1, "description": "1-based character index." },
                "sectionType": { "type": "string", "enum": ["NEXT_PAGE", "CONTINUOUS"], "default": "NEXT_PAGE" },
                "tabId": { "type": "string" }
            },
            "required": ["documentId", "index"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let index = args.get("index").and_then(|v| v.as_i64()).filter(|&i| i >= 1).ok_or_else(|| ToolError::user("index must be >= 1"))?;
            let section_type = args.get("sectionType").and_then(|v| v.as_str()).unwrap_or("NEXT_PAGE");
            let tab_id = args.get("tabId").and_then(|v| v.as_str());
            let docs = ctx.google().docs();
            if let Some(tid) = tab_id {
                get_document_tab(&docs, &doc_id, tid, "documentTab(body(content(endIndex)))").await?;
            }
            let mut loc = json!({ "index": index });
            if let Some(tid) = tab_id {
                loc["tabId"] = json!(tid);
            }
            execute_batch_update(
                &docs,
                &doc_id,
                &[json!({ "insertSectionBreak": { "location": loc, "sectionType": section_type } })],
                BatchUpdateOptions::default(),
            )
            .await?;
            Ok(format!(
                "Successfully inserted {section_type} section break at index {index}{}.",
                tab_id.map(|t| format!(" in tab {t}")).unwrap_or_default()
            ))
        },
    );
}

fn register_update_section_style(registry: &mut ToolRegistry) {
    registry.add(
        "updateSectionStyle",
        "Updates the style of a section identified by a character range. Supports flipping page orientation (landscape <-> portrait), setting margins, changing section type, and page numbering.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "startIndex": { "type": "integer", "minimum": 1 },
                "endIndex": { "type": "integer", "minimum": 1 },
                "flipPageOrientation": { "type": "boolean" },
                "sectionType": { "type": "string", "enum": ["SECTION_TYPE_UNSPECIFIED", "CONTINUOUS", "NEXT_PAGE"] },
                "marginTop": { "type": "number", "minimum": 0 },
                "marginBottom": { "type": "number", "minimum": 0 },
                "marginLeft": { "type": "number", "minimum": 0 },
                "marginRight": { "type": "number", "minimum": 0 },
                "pageNumberStart": { "type": "integer", "minimum": 1 },
                "tabId": { "type": "string" }
            },
            "required": ["documentId", "startIndex", "endIndex"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let start = args.get("startIndex").and_then(|v| v.as_i64()).ok_or_else(|| ToolError::user("Missing startIndex"))?;
            let end = args.get("endIndex").and_then(|v| v.as_i64()).ok_or_else(|| ToolError::user("Missing endIndex"))?;
            if start < 1 || end <= start {
                return Err(ToolError::user("endIndex must be greater than startIndex"));
            }
            let tab_id = args.get("tabId").and_then(|v| v.as_str());
            let docs = ctx.google().docs();
            if let Some(tid) = tab_id {
                get_document_tab(&docs, &doc_id, tid, "documentTab(body(content(endIndex)))").await?;
            }

            let mut ss = serde_json::Map::new();
            let mut fields = Vec::new();
            if let Some(v) = args.get("flipPageOrientation").and_then(|v| v.as_bool()) {
                ss.insert("flipPageOrientation".into(), json!(v));
                fields.push("flipPageOrientation");
            }
            if let Some(v) = args.get("sectionType").and_then(|v| v.as_str()) {
                ss.insert("sectionType".into(), json!(v));
                fields.push("sectionType");
            }
            for k in ["marginTop", "marginBottom", "marginLeft", "marginRight"] {
                if let Some(v) = args.get(k).and_then(|v| v.as_f64()) {
                    ss.insert(k.into(), json!({ "magnitude": v, "unit": "PT" }));
                    fields.push(k);
                }
            }
            if let Some(v) = args.get("pageNumberStart").and_then(|v| v.as_i64()) {
                ss.insert("pageNumberStart".into(), json!(v));
                fields.push("pageNumberStart");
            }
            if fields.is_empty() {
                return Err(ToolError::user("No section style options were provided. Set at least one of: flipPageOrientation, sectionType, marginTop, marginBottom, marginLeft, marginRight, pageNumberStart."));
            }

            let mut range = json!({ "startIndex": start, "endIndex": end });
            if let Some(tid) = tab_id {
                range["tabId"] = json!(tid);
            }
            execute_batch_update(
                &docs,
                &doc_id,
                &[json!({
                    "updateSectionStyle": {
                        "range": range,
                        "sectionStyle": Value::Object(ss),
                        "fields": fields.join(",")
                    }
                })],
                BatchUpdateOptions::default(),
            )
            .await?;

            Ok(format!(
                "Successfully updated section style ({}) for range {start}-{end}{}.",
                fields.join(", "),
                tab_id.map(|t| format!(" in tab {t}")).unwrap_or_default()
            ))
        },
    );
}

fn register_insert_image(registry: &mut ToolRegistry) {
    registry.add(
        "insertImage",
        "Inserts an inline image into a Google Document. Provide either a publicly accessible URL or a local file path. Local files are automatically uploaded to Google Drive before insertion.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "imageUrl": { "type": "string", "format": "uri", "description": "Publicly accessible URL to the image." },
                "localImagePath": { "type": "string", "description": "Path to a local image file (PNG, JPEG, GIF, WebP or BMP) inside the server's working directory. Not available in remote (httpStream) mode." },
                "index": { "type": "integer", "minimum": 1, "description": "1-based character index." },
                "width": { "type": "number", "minimum": 1, "description": "Width in points." },
                "height": { "type": "number", "minimum": 1, "description": "Height in points." },
                "tabId": { "type": "string" }
            },
            "required": ["documentId", "index"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let image_url = args.get("imageUrl").and_then(|v| v.as_str()).filter(|s| !s.is_empty());
            let local_path = args.get("localImagePath").and_then(|v| v.as_str()).filter(|s| !s.is_empty());
            match (image_url, local_path) {
                (None, None) => return Err(ToolError::user("Either imageUrl or localImagePath must be provided.")),
                (Some(_), Some(_)) => return Err(ToolError::user("Provide only one of imageUrl or localImagePath, not both.")),
                _ => {}
            }
            let index = args.get("index").and_then(|v| v.as_i64()).filter(|&i| i >= 1).ok_or_else(|| ToolError::user("index must be >= 1"))?;
            let width = args.get("width").and_then(|v| v.as_f64());
            let height = args.get("height").and_then(|v| v.as_f64());
            let tab_id = args.get("tabId").and_then(|v| v.as_str());

            let local_image = match local_path {
                // In remote mode the path names a file on the shared server, not on the caller's machine.
                Some(_) if ctx.is_remote => {
                    return Err(ToolError::user(
                        "localImagePath is not available when the server runs in httpStream mode. Use imageUrl instead.",
                    ));
                }
                Some(lp) => Some(load_local_image(lp).await?),
                None => None,
            };

            let docs = ctx.google().docs();
            if let Some(tid) = tab_id {
                get_document_tab(&docs, &doc_id, tid, "documentTab(body(content(endIndex)))").await?;
            }

            let mut warning = None;
            if let Some(image) = local_image {
                let drive = ctx.google().drive();
                let parent_folder_id = drive
                    .files_get(
                        &doc_id,
                        &[("fields", "parents".to_string()), ("supportsAllDrives", "true".to_string())],
                    )
                    .await
                    .ok()
                    .and_then(|d| d.get("parents").and_then(|p| p.get(0)).and_then(|v| v.as_str()).map(ToString::to_string));
                let file_id = upload_image_to_drive(&drive, &image, parent_folder_id.as_deref()).await?;

                let deployment_id = std::env::var("APPS_SCRIPT_DEPLOYMENT_ID").ok().filter(|s| !s.is_empty());
                if let Some(dep_id) = deployment_id {
                    insert_image_via_apps_script(
                        &docs,
                        &ctx.google().script(),
                        &dep_id,
                        &doc_id,
                        &file_id,
                        index,
                        tab_id,
                    )
                    .await?;
                    return Ok(format!(
                        "Successfully inserted local image at index {index} via Apps Script{}.",
                        tab_id.map(|t| format!(" in tab {t}")).unwrap_or_default()
                    ));
                }
                warning = insert_drive_image(&docs, &drive, &doc_id, &file_id, index, (width, height), tab_id).await?;
            } else if let Some(url) = image_url {
                insert_inline_image(&docs, &doc_id, url, index, width, height, tab_id).await?;
            }

            let size_info = match (width, height) {
                (Some(w), Some(h)) => format!(" with size {w}x{h}pt"),
                _ => String::new(),
            };
            Ok(format!(
                "Successfully inserted image at index {index}{size_info}{}.{}",
                tab_id.map(|t| format!(" in tab {t}")).unwrap_or_default(),
                warning.map(|w| format!(" {w}")).unwrap_or_default()
            ))
        },
    );
}

fn parse_to_rfc3339(input: &str) -> ToolResult<String> {
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(input) {
        return Ok(dt.with_timezone(&chrono::Utc).to_rfc3339());
    }
    if let Ok(d) = chrono::NaiveDate::parse_from_str(input, "%Y-%m-%d") {
        let dt = d.and_hms_opt(0, 0, 0).unwrap().and_utc();
        return Ok(dt.to_rfc3339());
    }
    if let Ok(ndt) = chrono::NaiveDateTime::parse_from_str(input, "%Y-%m-%dT%H:%M:%S") {
        return Ok(ndt.and_utc().to_rfc3339());
    }
    Err(ToolError::user(format!("Invalid date/time value: \"{input}\"")))
}

fn register_insert_date_chip(registry: &mut ToolRegistry) {
    registry.add(
        "insertDateChip",
        "Inserts a Google Docs date smart chip at a specific paragraph location. This creates a real date element, not plain text.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "index": { "type": "integer", "minimum": 1 },
                "date": { "type": "string", "minLength": 1, "description": "ISO 8601 date or date-time string." },
                "timeZoneId": { "type": "string" },
                "locale": { "type": "string" },
                "dateFormat": {
                    "type": "string",
                    "enum": [
                        "DATE_FORMAT_UNSPECIFIED",
                        "DATE_FORMAT_MONTH_DAY_ABBREVIATED",
                        "DATE_FORMAT_MONTH_DAY_FULL",
                        "DATE_FORMAT_MONTH_DAY_YEAR_ABBREVIATED",
                        "DATE_FORMAT_ISO8601"
                    ]
                },
                "timeFormat": {
                    "type": "string",
                    "enum": [
                        "TIME_FORMAT_UNSPECIFIED",
                        "TIME_FORMAT_DISABLED",
                        "TIME_FORMAT_HOUR_MINUTE",
                        "TIME_FORMAT_HOUR_MINUTE_TIMEZONE"
                    ]
                },
                "tabId": { "type": "string" }
            },
            "required": ["documentId", "index", "date"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let index = args.get("index").and_then(|v| v.as_i64()).filter(|&i| i >= 1).ok_or_else(|| ToolError::user("index must be >= 1"))?;
            let date_str = req_str(&args, "date")?;
            let ts = parse_to_rfc3339(date_str)?;
            let tab_id = args.get("tabId").and_then(|v| v.as_str());
            let docs = ctx.google().docs();
            if let Some(tid) = tab_id {
                get_document_tab(&docs, &doc_id, tid, "documentTab(body(content(endIndex)))").await?;
            }
            let mut loc = json!({ "index": index });
            if let Some(tid) = tab_id {
                loc["tabId"] = json!(tid);
            }
            let mut props = serde_json::Map::new();
            props.insert("timestamp".into(), json!(ts));
            for k in ["timeZoneId", "locale", "dateFormat", "timeFormat"] {
                if let Some(v) = args.get(k).and_then(|v| v.as_str()) {
                    props.insert(k.into(), json!(v));
                }
            }
            execute_batch_update(
                &docs,
                &doc_id,
                &[json!({ "insertDate": { "location": loc, "dateElementProperties": Value::Object(props) } })],
                BatchUpdateOptions::default(),
            )
            .await?;
            Ok(format!(
                "Successfully inserted a date chip at index {index}{}.",
                tab_id.map(|t| format!(" in tab {t}")).unwrap_or_default()
            ))
        },
    );
}

fn register_insert_person(registry: &mut ToolRegistry) {
    registry.add(
        "insertPerson",
        "Inserts a Google Docs person smart chip at a specific paragraph location using an email address.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "index": { "type": "integer", "minimum": 1 },
                "email": { "type": "string", "format": "email" },
                "name": { "type": "string" },
                "tabId": { "type": "string" }
            },
            "required": ["documentId", "index", "email"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let index = args.get("index").and_then(|v| v.as_i64()).filter(|&i| i >= 1).ok_or_else(|| ToolError::user("index must be >= 1"))?;
            let email = req_str(&args, "email")?;
            let tab_id = args.get("tabId").and_then(|v| v.as_str());
            let docs = ctx.google().docs();
            if let Some(tid) = tab_id {
                get_document_tab(&docs, &doc_id, tid, "documentTab(body(content(endIndex)))").await?;
            }
            let mut loc = json!({ "index": index });
            if let Some(tid) = tab_id {
                loc["tabId"] = json!(tid);
            }
            let mut props = json!({ "email": email });
            if let Some(name) = args.get("name").and_then(|v| v.as_str()) {
                props["name"] = json!(name);
            }
            execute_batch_update(
                &docs,
                &doc_id,
                &[json!({ "insertPerson": { "location": loc, "personProperties": props } })],
                BatchUpdateOptions::default(),
            )
            .await?;
            Ok(format!(
                "Successfully inserted a person chip at index {index}{}.",
                tab_id.map(|t| format!(" in tab {t}")).unwrap_or_default()
            ))
        },
    );
}

fn register_insert_rich_link(registry: &mut ToolRegistry) {
    registry.add(
        "insertRichLink",
        "Inserts a Google Docs rich link smart chip at a specific paragraph location. Use for Google resource links such as Drive files or Calendar events.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "index": { "type": "integer", "minimum": 1 },
                "uri": { "type": "string", "format": "uri" },
                "mimeType": { "type": "string" },
                "title": { "type": "string" },
                "tabId": { "type": "string" }
            },
            "required": ["documentId", "index", "uri"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let index = args.get("index").and_then(|v| v.as_i64()).filter(|&i| i >= 1).ok_or_else(|| ToolError::user("index must be >= 1"))?;
            let uri = req_str(&args, "uri")?;
            url::Url::parse(uri).map_err(|_| ToolError::user(format!("Invalid URI: {uri}")))?;
            let tab_id = args.get("tabId").and_then(|v| v.as_str());
            let docs = ctx.google().docs();
            if let Some(tid) = tab_id {
                get_document_tab(&docs, &doc_id, tid, "documentTab(body(content(endIndex)))").await?;
            }
            let mut loc = json!({ "index": index });
            if let Some(tid) = tab_id {
                loc["tabId"] = json!(tid);
            }
            let mut props = json!({ "uri": uri });
            if let Some(mt) = args.get("mimeType").and_then(|v| v.as_str()) {
                props["mimeType"] = json!(mt);
            }
            if let Some(t) = args.get("title").and_then(|v| v.as_str()) {
                props["title"] = json!(t);
            }
            execute_batch_update(
                &docs,
                &doc_id,
                &[json!({ "insertRichLink": { "location": loc, "richLinkProperties": props } })],
                BatchUpdateOptions::default(),
            )
            .await?;
            Ok(format!(
                "Successfully inserted a rich link at index {index}{}.",
                tab_id.map(|t| format!(" in tab {t}")).unwrap_or_default()
            ))
        },
    );
}

fn register_list_smart_chips(registry: &mut ToolRegistry) {
    registry.add(
        "listSmartChips",
        "Lists smart chips in a Google Document, including date elements, person mentions, and rich links.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "tabId": { "type": "string" }
            },
            "required": ["documentId"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let tab_id = args.get("tabId").and_then(|v| v.as_str());
            let doc = ctx
                .google()
                .docs()
                .get(
                    &doc_id,
                    DocumentGetOptions {
                        include_tabs_content: tab_id.map(|_| true),
                        fields: Some(build_document_get_fields(SMART_CHIP_BODY_FIELDS, tab_id)),
                        ..Default::default()
                    },
                )
                .await?;
            let chips = extract_smart_chips(&doc, tab_id);
            Ok(serde_json::to_string_pretty(&json!({ "smartChips": chips })).unwrap())
        },
    );
}

fn register_clone_table(registry: &mut ToolRegistry) {
    registry.add(
        "cloneTable",
        "Clones a source Google Docs table into a target document, preserving text, column widths, row styles, cell styles, and pinned header rows where supported.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "sourceDocumentId": { "type": "string", "minLength": 1 },
                "sourceTableId": { "type": "string", "minLength": 1 },
                "index": { "type": "integer", "minimum": 1 },
                "sourceTabId": { "type": "string" },
                "targetTabId": { "type": "string" },
                "copyColumnWidths": { "type": "boolean", "default": true },
                "copyRowStyles": { "type": "boolean", "default": true },
                "copyCellStyles": { "type": "boolean", "default": true },
                "copyPinnedHeaderRows": { "type": "boolean", "default": true },
                "copyHeaderBold": { "type": "boolean", "default": true }
            },
            "required": ["documentId", "sourceDocumentId", "sourceTableId", "index"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let src_doc_id = req_str(&args, "sourceDocumentId")?.to_string();
            let src_table_id = req_str(&args, "sourceTableId")?.to_string();
            let index = args.get("index").and_then(|v| v.as_i64()).filter(|&i| i >= 1).ok_or_else(|| ToolError::user("index must be >= 1"))?;
            let src_tab = args.get("sourceTabId").and_then(|v| v.as_str());
            let tgt_tab = args.get("targetTabId").and_then(|v| v.as_str());
            let copy_col_widths = args.get("copyColumnWidths").and_then(|v| v.as_bool()).unwrap_or(true);
            let copy_row_styles = args.get("copyRowStyles").and_then(|v| v.as_bool()).unwrap_or(true);
            let copy_cell_styles = args.get("copyCellStyles").and_then(|v| v.as_bool()).unwrap_or(true);
            let copy_pinned = args.get("copyPinnedHeaderRows").and_then(|v| v.as_bool()).unwrap_or(true);
            let copy_bold = args.get("copyHeaderBold").and_then(|v| v.as_bool()).unwrap_or(true);

            let docs = ctx.google().docs();
            let src_doc = docs
                .get(
                    &src_doc_id,
                    DocumentGetOptions {
                        include_tabs_content: src_tab.map(|_| true),
                        fields: Some(build_document_get_fields(CLONE_TABLE_SOURCE_BODY_FIELDS, src_tab)),
                        ..Default::default()
                    },
                )
                .await?;
            let snapshot = extract_table_snapshot(&src_doc, &src_table_id, src_tab).ok_or_else(|| {
                ToolError::user(format!(
                    "Source table \"{src_table_id}\" was not found in source document {src_doc_id}."
                ))
            })?;
            if snapshot.row_count == 0 || snapshot.column_count == 0 {
                return Err(ToolError::user(format!(
                    "Source table \"{src_table_id}\" is empty and cannot be cloned."
                )));
            }

            if let Some(tid) = tgt_tab {
                get_document_tab(&docs, &doc_id, tid, "documentTab(body(content(endIndex)))").await?;
            }

            let insert_reqs = build_insert_table_with_data_requests(&snapshot.data, index, false, tgt_tab)?;
            execute_batch_update_with_splitting(&docs, &doc_id, &insert_reqs, BatchUpdateOptions::default()).await?;

            let tgt_doc = docs
                .get(
                    &doc_id,
                    DocumentGetOptions {
                        include_tabs_content: tgt_tab.map(|_| true),
                        fields: Some(build_document_get_fields(CLONE_TABLE_TARGET_BODY_FIELDS, tgt_tab)),
                        ..Default::default()
                    },
                )
                .await?;

            let mut candidates: Vec<_> = extract_document_tables(&tgt_doc, tgt_tab)
                .into_iter()
                .filter(|t| {
                    t.start_index.is_some_and(|s| s >= index)
                        && t.row_count == snapshot.row_count
                        && t.column_count == snapshot.column_count
                })
                .collect();
            candidates.sort_by_key(|t| t.start_index.unwrap_or(i64::MAX));
            let target_table = candidates.into_iter().next().ok_or_else(|| {
                ToolError::user("Cloned target table was inserted, but could not be re-located safely for style copying.")
            })?;
            let tgt_start = target_table.start_index.unwrap();

            let mut style_reqs = Vec::new();
            if copy_col_widths {
                for cs in &snapshot.column_styles {
                    if cs.width_type.as_deref() == Some("FIXED_WIDTH")
                        && let Some(w) = cs.width_pt
                    {
                        style_reqs.push(build_table_column_width_request(
                            tgt_start,
                            &[cs.column_index],
                            w,
                            tgt_tab,
                        ));
                    }
                }
            }
            if copy_row_styles {
                for rs in &snapshot.row_styles {
                    if let Some(req) = build_table_row_style_request(
                        tgt_start,
                        &[rs.row_index],
                        rs.min_row_height_pt,
                        rs.prevent_overflow,
                        tgt_tab,
                    ) {
                        style_reqs.push(req);
                    }
                }
            }
            if copy_pinned && snapshot.pinned_header_rows_count > 0 {
                style_reqs.push(build_pin_table_header_rows_request(
                    tgt_start,
                    snapshot.pinned_header_rows_count,
                    tgt_tab,
                ));
            }
            if copy_cell_styles {
                for cs in &snapshot.cell_styles {
                    let args_style = TableCellStyleArgs {
                        background_color: cs.background_color.clone(),
                        content_alignment: cs.content_alignment.clone(),
                        padding_top_pt: cs.padding_top_pt,
                        padding_bottom_pt: cs.padding_bottom_pt,
                        padding_left_pt: cs.padding_left_pt,
                        padding_right_pt: cs.padding_right_pt,
                        border_top: cs.border_top.clone(),
                        border_bottom: cs.border_bottom.clone(),
                        border_left: cs.border_left.clone(),
                        border_right: cs.border_right.clone(),
                        ..Default::default()
                    };
                    if let Some(built) = build_table_cell_style_request(
                        tgt_start,
                        cs.row_index,
                        cs.column_index,
                        &args_style,
                        tgt_tab,
                    ) {
                        style_reqs.push(built.request);
                    }
                }
            }
            if copy_bold {
                for cs in &snapshot.cell_styles {
                    if !cs.has_bold_text {
                        continue;
                    }
                    let Some(tc) = target_table
                        .cells
                        .iter()
                        .find(|c| c.row_index == cs.row_index && c.column_index == cs.column_index)
                    else {
                        continue;
                    };
                    let Some(cstart) = tc.content_start_index else {
                        continue;
                    };
                    let text = snapshot
                        .data
                        .get(cs.row_index as usize)
                        .and_then(|r| r.get(cs.column_index as usize))
                        .map(String::as_str)
                        .unwrap_or("");
                    if text.is_empty() {
                        continue;
                    }
                    let st = TextStyleArgs {
                        bold: Some(true),
                        ..Default::default()
                    };
                    if let Some(built) = build_update_text_style_request(
                        cstart,
                        cstart + utf16_len(text),
                        &st,
                        tgt_tab,
                    )? {
                        style_reqs.push(built.request);
                    }
                }
            }

            if !style_reqs.is_empty() {
                execute_batch_update_with_splitting(&docs, &doc_id, &style_reqs, BatchUpdateOptions::default()).await?;
            }

            Ok(format!(
                "Successfully cloned {src_table_id} into {doc_id} at index {index}."
            ))
        },
    );
}

fn register_list_document_tables(registry: &mut ToolRegistry) {
    registry.add(
        "listDocumentTables",
        "Lists tables in a Google Document with stable MCP table IDs, ranges, and dimensions. Use this before table-specific editing tools.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "tabId": { "type": "string" }
            },
            "required": ["documentId"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let tab_id = args.get("tabId").and_then(|v| v.as_str());
            let doc = ctx
                .google()
                .docs()
                .get(
                    &doc_id,
                    DocumentGetOptions {
                        include_tabs_content: tab_id.map(|_| true),
                        fields: Some(build_document_get_fields(TABLE_CONTENT_BASIC_BODY_FIELDS, tab_id)),
                        ..Default::default()
                    },
                )
                .await?;
            let tables: Vec<Value> = extract_document_tables(&doc, tab_id)
                .into_iter()
                .map(|t| {
                    json!({
                        "tableId": t.table_id,
                        "startIndex": t.start_index,
                        "endIndex": t.end_index,
                        "rowCount": t.row_count,
                        "columnCount": t.column_count
                    })
                })
                .collect();
            Ok(serde_json::to_string_pretty(&json!({ "tables": tables })).unwrap())
        },
    );
}

fn register_get_table_structure(registry: &mut ToolRegistry) {
    registry.add(
        "getTableStructure",
        "Returns detailed structure for a table in a Google Document, including row/column counts and extracted cell text.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "tableId": { "type": "string", "minLength": 1 },
                "tabId": { "type": "string" }
            },
            "required": ["documentId", "tableId"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let table_id = req_str(&args, "tableId")?.to_string();
            let tab_id = args.get("tabId").and_then(|v| v.as_str());
            let doc = ctx
                .google()
                .docs()
                .get(
                    &doc_id,
                    DocumentGetOptions {
                        include_tabs_content: tab_id.map(|_| true),
                        fields: Some(build_document_get_fields(TABLE_CONTENT_INDEXED_BODY_FIELDS, tab_id)),
                        ..Default::default()
                    },
                )
                .await?;
            let table = get_table_by_id(&doc, &table_id, tab_id)
                .ok_or_else(|| ToolError::user(format!("Table \"{table_id}\" not found in document.")))?;
            Ok(serde_json::to_string_pretty(&table).unwrap())
        },
    );
}

fn register_find_sections_by_heading(registry: &mut ToolRegistry) {
    registry.add(
        "findSectionsByHeading",
        "Finds heading-based sections in a Google Document and reports heading ranges plus the first table that follows each heading.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "headings": {
                    "type": "array",
                    "items": { "type": "string", "minLength": 1 },
                    "minItems": 1,
                    "maxItems": 50
                },
                "tabId": { "type": "string" }
            },
            "required": ["documentId", "headings"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let headings: Vec<String> = serde_json::from_value(
                args.get("headings").cloned().unwrap_or(Value::Null),
            )
            .map_err(|e| ToolError::user(format!("Invalid headings array: {e}")))?;
            let tab_id = args.get("tabId").and_then(|v| v.as_str());
            let doc = ctx
                .google()
                .docs()
                .get(
                    &doc_id,
                    DocumentGetOptions {
                        include_tabs_content: tab_id.map(|_| true),
                        fields: Some(build_document_get_fields(HEADING_BODY_FIELDS, tab_id)),
                        ..Default::default()
                    },
                )
                .await?;
            let sections = find_headings(&doc, &headings, tab_id);
            Ok(serde_json::to_string_pretty(&json!({ "sections": sections })).unwrap())
        },
    );
}

fn register_replace_table_row_data(registry: &mut ToolRegistry) {
    registry.add(
        "replaceTableRowData",
        "Replaces the plain-text contents of a single row in an existing Google Docs table while preserving the table structure and formatting.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "tableId": { "type": "string", "minLength": 1 },
                "rowIndex": { "type": "integer", "minimum": 0 },
                "values": { "type": "array", "items": { "type": "string" }, "maxItems": 50 },
                "tabId": { "type": "string" }
            },
            "required": ["documentId", "tableId", "rowIndex", "values"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let table_id = req_str(&args, "tableId")?.to_string();
            let row_index = args.get("rowIndex").and_then(|v| v.as_i64()).ok_or_else(|| ToolError::user("Missing rowIndex"))?;
            let values: Vec<String> = serde_json::from_value(args.get("values").cloned().unwrap_or(Value::Null))
                .map_err(|e| ToolError::user(format!("Invalid values: {e}")))?;
            let tab_id = args.get("tabId").and_then(|v| v.as_str());
            let docs = ctx.google().docs();
            let doc = docs
                .get(
                    &doc_id,
                    DocumentGetOptions {
                        include_tabs_content: tab_id.map(|_| true),
                        fields: Some(build_document_get_fields(TABLE_CONTENT_INDEXED_BODY_FIELDS, tab_id)),
                        ..Default::default()
                    },
                )
                .await?;
            let table = get_table_by_id(&doc, &table_id, tab_id)
                .ok_or_else(|| ToolError::user(format!("Table \"{table_id}\" not found in document.")))?;
            replace_table_row_data(&docs, &doc_id, &table, row_index, &values, tab_id).await?;
            Ok(format!("Successfully replaced row {row_index} in table {table_id}."))
        },
    );
}

fn register_append_table_rows(registry: &mut ToolRegistry) {
    registry.add(
        "appendTableRows",
        "Appends one or more plain-text rows to the end of an existing Google Docs table while preserving the table structure.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "tableId": { "type": "string", "minLength": 1 },
                "rows": {
                    "type": "array",
                    "items": { "type": "array", "items": { "type": "string" }, "maxItems": 50 },
                    "minItems": 1,
                    "maxItems": 200
                },
                "tabId": { "type": "string" }
            },
            "required": ["documentId", "tableId", "rows"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let table_id = req_str(&args, "tableId")?.to_string();
            let rows: Vec<Vec<String>> = serde_json::from_value(args.get("rows").cloned().unwrap_or(Value::Null))
                .map_err(|e| ToolError::user(format!("Invalid rows: {e}")))?;
            let tab_id = args.get("tabId").and_then(|v| v.as_str());
            let docs = ctx.google().docs();
            let field_mask = build_document_get_fields(TABLE_CONTENT_INDEXED_BODY_FIELDS, tab_id);

            let doc = docs
                .get(
                    &doc_id,
                    DocumentGetOptions {
                        include_tabs_content: tab_id.map(|_| true),
                        fields: Some(field_mask.clone()),
                        ..Default::default()
                    },
                )
                .await?;
            let table = get_table_by_id(&doc, &table_id, tab_id)
                .ok_or_else(|| ToolError::user(format!("Table \"{table_id}\" not found in document.")))?;
            let table_start = table.start_index.ok_or_else(|| {
                ToolError::user(format!("Table \"{table_id}\" does not expose a valid table start index."))
            })?;

            for (offset, row_vals) in rows.iter().enumerate() {
                if row_vals.len() as i64 > table.column_count {
                    return Err(ToolError::user(format!(
                        "Row {offset} has {} values, but table {table_id} only has {} columns.",
                        row_vals.len(),
                        table.column_count
                    )));
                }
            }

            let insert_reqs: Vec<Value> = rows
                .iter()
                .map(|_| build_insert_table_row_request(table_start, table.row_count - 1, true, tab_id))
                .collect();
            execute_batch_update_with_splitting(&docs, &doc_id, &insert_reqs, BatchUpdateOptions::default()).await?;

            let first_appended = table.row_count;
            for (offset, row_vals) in rows.iter().enumerate() {
                let refreshed = docs
                    .get(
                        &doc_id,
                        DocumentGetOptions {
                            include_tabs_content: tab_id.map(|_| true),
                            fields: Some(field_mask.clone()),
                            ..Default::default()
                        },
                    )
                    .await?;
                let cur_table = get_table_by_id(&refreshed, &table_id, tab_id).ok_or_else(|| {
                    ToolError::user(format!("Table \"{table_id}\" could not be re-fetched while populating appended rows."))
                })?;
                replace_table_row_data(&docs, &doc_id, &cur_table, first_appended + offset as i64, row_vals, tab_id).await?;
            }

            Ok(format!("Successfully appended {} row(s) to table {table_id}.", rows.len()))
        },
    );
}

fn register_delete_table_rows(registry: &mut ToolRegistry) {
    registry.add(
        "deleteTableRows",
        "Deletes one or more rows from an existing Google Docs table without replacing the whole document.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "tableId": { "type": "string", "minLength": 1 },
                "rowStart": { "type": "integer", "minimum": 0 },
                "rowCount": { "type": "integer", "minimum": 1 },
                "tabId": { "type": "string" }
            },
            "required": ["documentId", "tableId", "rowStart", "rowCount"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let table_id = req_str(&args, "tableId")?.to_string();
            let row_start = args.get("rowStart").and_then(|v| v.as_i64()).ok_or_else(|| ToolError::user("Missing rowStart"))?;
            let row_count = args.get("rowCount").and_then(|v| v.as_i64()).filter(|&n| n >= 1).ok_or_else(|| ToolError::user("rowCount must be >= 1"))?;
            let tab_id = args.get("tabId").and_then(|v| v.as_str());
            let docs = ctx.google().docs();
            let doc = docs
                .get(
                    &doc_id,
                    DocumentGetOptions {
                        include_tabs_content: tab_id.map(|_| true),
                        fields: Some(build_document_get_fields(TABLE_CONTENT_BASIC_BODY_FIELDS, tab_id)),
                        ..Default::default()
                    },
                )
                .await?;
            let table = get_table_by_id(&doc, &table_id, tab_id)
                .ok_or_else(|| ToolError::user(format!("Table \"{table_id}\" not found in document.")))?;
            let start_idx = table.start_index.ok_or_else(|| {
                ToolError::user(format!("Table \"{table_id}\" does not expose a valid table start index."))
            })?;
            if row_start + row_count > table.row_count {
                return Err(ToolError::user(format!(
                    "Requested rows {row_start}-{} exceed table {table_id} row count {}.",
                    row_start + row_count - 1,
                    table.row_count
                )));
            }
            let reqs: Vec<Value> = ((row_start)..(row_start + row_count))
                .rev()
                .map(|r| build_delete_table_row_request(start_idx, r, tab_id))
                .collect();
            execute_batch_update(&docs, &doc_id, &reqs, BatchUpdateOptions::default()).await?;
            Ok(format!("Successfully deleted {row_count} row(s) from table {table_id}."))
        },
    );
}
