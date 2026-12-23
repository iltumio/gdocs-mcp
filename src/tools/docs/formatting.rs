use std::collections::BTreeSet;

use serde_json::{Value, json};

use crate::docs_helpers::{
    BatchUpdateOptions, MAX_BATCH_UPDATE_REQUESTS, TABLE_INDEX_BODY_FIELDS, TableCellStyleArgs,
    build_document_get_fields, build_pin_table_header_rows_request, build_table_border,
    build_table_cell_style_request, build_table_column_width_request,
    build_table_row_style_request, build_update_paragraph_style_request,
    build_update_text_style_request, execute_batch_update, find_text_range, get_paragraph_range,
};
use crate::error::{ToolError, ToolResult};
use crate::google::docs::DocumentGetOptions;
use crate::mcp::{ToolContext, ToolRegistry};
use crate::suggestions::{suggest_mode_note, validate_suggest_mode_requests};
use crate::tools::docs::structure_helpers::get_table_by_id;
use crate::types::{
    ParagraphStyleArgs, TextStyleArgs, document_id_prop, hex_to_rgb_color, paragraph_style_schema,
    range_schema, text_find_schema, text_style_schema, validate_hex_color,
};

pub fn register(registry: &mut ToolRegistry) {
    register_apply_text_style(registry);
    register_batch_apply_text_style(registry);
    register_apply_paragraph_style(registry);
    register_update_table_cell_style(registry);
    register_update_table_column_width(registry);
    register_update_table_row_style(registry);
    register_update_table_borders(registry);
}

fn req_str<'a>(args: &'a Value, key: &str) -> ToolResult<&'a str> {
    args.get(key)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ToolError::user(format!("Missing required string parameter: {key}")))
}

fn register_apply_text_style(registry: &mut ToolRegistry) {
    registry.add(
        "applyTextStyle",
        "Applies character-level formatting (bold, italic, color, font, etc.) to text identified by a character range or by searching for a text string. This is the primary tool for styling text in a document.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "target": {
                    "anyOf": [range_schema(), text_find_schema()],
                    "description": "Specify the target range either by start/end indices or by finding specific text."
                },
                "style": text_style_schema(),
                "tabId": { "type": "string" },
                "suggestMode": { "type": "boolean", "default": false }
            },
            "required": ["documentId", "target", "style"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let target = args.get("target").and_then(|v| v.as_object()).ok_or_else(|| ToolError::user("Missing target"))?;
            let style: TextStyleArgs = serde_json::from_value(args.get("style").cloned().unwrap_or(Value::Null))
                .map_err(|e| ToolError::user(format!("Invalid style: {e}")))?;
            style.validate()?;
            let tab_id = args.get("tabId").and_then(|v| v.as_str());
            let suggest_mode = args.get("suggestMode").and_then(|v| v.as_bool()).unwrap_or(false);
            let docs = ctx.google().docs();

            let (start, end) = if let Some(find) = target.get("textToFind").and_then(|v| v.as_str()) {
                let instance = target.get("matchInstance").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
                let range = find_text_range(&docs, &doc_id, find, instance, tab_id)
                    .await?
                    .ok_or_else(|| {
                        ToolError::user(format!(
                            "Could not find instance {instance} of text \"{find}\"{}.",
                            tab_id.map(|t| format!(" in tab {t}")).unwrap_or_default()
                        ))
                    })?;
                (range.start_index, range.end_index)
            } else {
                let s = target.get("startIndex").and_then(|v| v.as_i64()).ok_or_else(|| ToolError::user("Target range could not be determined."))?;
                let e = target.get("endIndex").and_then(|v| v.as_i64()).ok_or_else(|| ToolError::user("Target range could not be determined."))?;
                (s, e)
            };

            if end <= start {
                return Err(ToolError::user("End index must be greater than start index for styling."));
            }

            let Some(built) = build_update_text_style_request(start, end, &style, tab_id)? else {
                return Ok("No valid text styling options were provided.".to_string());
            };
            if suggest_mode
                && let Some(problem) = validate_suggest_mode_requests(std::slice::from_ref(&built.request))
            {
                return Err(ToolError::user(problem));
            }
            let res = execute_batch_update(&docs, &doc_id, &[built.request], BatchUpdateOptions { suggest_mode }).await?;
            let base = format!(
                "Successfully applied text style ({}) to range {start}-{end}{}",
                built.fields.join(", "),
                tab_id.map(|t| format!(" in tab {t}")).unwrap_or_default()
            );
            if suggest_mode {
                return Ok(format!(
                    "{base} as suggestions.{}",
                    suggest_mode_note(
                        res.get("commentUpdateState").and_then(|v| v.as_str()),
                        res.get("suggestionResponses").and_then(|v| v.as_array()).map(Vec::as_slice),
                        false
                    )
                ));
            }
            Ok(format!("{base}."))
        },
    );
}

fn register_batch_apply_text_style(registry: &mut ToolRegistry) {
    registry.add(
        "batchApplyTextStyle",
        "Applies character-level formatting (bold, italic, color, font, etc.) to MANY ranges in a single tool call, instead of one applyTextStyle call per range. Internally chunks into batches of up to 50 requests per Docs API call.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "operations": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 500,
                    "items": {
                        "type": "object",
                        "properties": {
                            "target": { "anyOf": [range_schema(), text_find_schema()] },
                            "style": text_style_schema()
                        },
                        "required": ["target", "style"],
                        "additionalProperties": false
                    }
                },
                "tabId": { "type": "string" },
                "suggestMode": { "type": "boolean", "default": false }
            },
            "required": ["documentId", "operations"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let ops = args
                .get("operations")
                .and_then(|v| v.as_array())
                .ok_or_else(|| ToolError::user("Missing operations array"))?;
            if ops.is_empty() || ops.len() > 500 {
                return Err(ToolError::user("operations must contain between 1 and 500 items."));
            }
            let tab_id = args.get("tabId").and_then(|v| v.as_str());
            let suggest_mode = args.get("suggestMode").and_then(|v| v.as_bool()).unwrap_or(false);
            let docs = ctx.google().docs();

            let mut requests = Vec::new();
            let mut skipped: Vec<Value> = Vec::new();
            let mut fields_seen = BTreeSet::new();

            for (i, op) in ops.iter().enumerate() {
                let Some(target) = op.get("target").and_then(|v| v.as_object()) else {
                    skipped.push(json!({ "index": i, "reason": "Missing target." }));
                    continue;
                };
                let style: TextStyleArgs = match serde_json::from_value(op.get("style").cloned().unwrap_or(Value::Null)) {
                    Ok(s) => s,
                    Err(e) => {
                        skipped.push(json!({ "index": i, "reason": format!("Invalid style: {e}") }));
                        continue;
                    }
                };
                if let Err(e) = style.validate() {
                    skipped.push(json!({ "index": i, "reason": e.to_string() }));
                    continue;
                }

                let resolved = if let Some(find) = target.get("textToFind").and_then(|v| v.as_str()) {
                    let instance = target.get("matchInstance").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
                    match find_text_range(&docs, &doc_id, find, instance, tab_id).await {
                        Ok(Some(r)) => Some((r.start_index, r.end_index)),
                        Ok(None) => {
                            skipped.push(json!({
                                "index": i,
                                "reason": format!("Could not find instance {instance} of text \"{find}\".")
                            }));
                            None
                        }
                        Err(e) => {
                            skipped.push(json!({ "index": i, "reason": e.to_string() }));
                            None
                        }
                    }
                } else {
                    match (
                        target.get("startIndex").and_then(|v| v.as_i64()),
                        target.get("endIndex").and_then(|v| v.as_i64()),
                    ) {
                        (Some(s), Some(e)) if e > s => Some((s, e)),
                        _ => {
                            skipped.push(json!({ "index": i, "reason": "Target range could not be determined." }));
                            None
                        }
                    }
                };

                let Some((s, e)) = resolved else { continue };
                match build_update_text_style_request(s, e, &style, tab_id) {
                    Ok(Some(built)) => {
                        for f in built.fields {
                            fields_seen.insert(f);
                        }
                        requests.push(built.request);
                    }
                    Ok(None) => skipped.push(json!({ "index": i, "reason": "No valid text styling options were provided." })),
                    Err(err) => skipped.push(json!({ "index": i, "reason": err.to_string() })),
                }
            }

            if requests.is_empty() {
                return Err(ToolError::user(format!(
                    "No operations could be applied. Skipped: {}",
                    serde_json::to_string(&skipped).unwrap_or_default()
                )));
            }
            if suggest_mode
                && let Some(problem) = validate_suggest_mode_requests(&requests)
            {
                return Err(ToolError::user(problem));
            }

            let total_chunks = requests.len().div_ceil(MAX_BATCH_UPDATE_REQUESTS);
            let mut api_calls = 0usize;
            let mut chunk_states: Vec<Option<String>> = Vec::new();
            let mut suggestion_responses: Vec<Value> = Vec::new();

            for chunk in requests.chunks(MAX_BATCH_UPDATE_REQUESTS) {
                match execute_batch_update(&docs, &doc_id, chunk, BatchUpdateOptions { suggest_mode }).await {
                    Ok(res) => {
                        if let Some(arr) = res.get("suggestionResponses").and_then(|v| v.as_array()) {
                            suggestion_responses.extend(arr.iter().cloned());
                        }
                        if suggest_mode {
                            chunk_states.push(
                                res.get("commentUpdateState")
                                    .and_then(|v| v.as_str())
                                    .map(ToString::to_string),
                            );
                        }
                        api_calls += 1;
                    }
                    Err(e) => {
                        return Err(ToolError::user(format!(
                            "Batch failed after {api_calls} of {total_chunks} chunk(s) succeeded ({} of {} operations applied before the error). Error: {e}",
                            (api_calls * MAX_BATCH_UPDATE_REQUESTS).min(requests.len()),
                            requests.len()
                        )));
                    }
                }
            }

            let fields_str: Vec<&str> = fields_seen.iter().map(String::as_str).collect();
            let mut summary = format!(
                "Applied {}/{} text style operation(s) ({}) to doc {doc_id} in {api_calls} Docs API call(s)",
                requests.len(),
                ops.len(),
                fields_str.join(", ")
            );
            if suggest_mode {
                let eff_state = if chunk_states.iter().all(|s| s.as_deref() == Some("ALL_SAVED")) {
                    Some("ALL_SAVED")
                } else {
                    chunk_states
                        .iter()
                        .find(|s| s.as_deref() != Some("ALL_SAVED"))
                        .and_then(|s| s.as_deref())
                };
                summary.push_str(" as suggestions.");
                summary.push_str(&suggest_mode_note(eff_state, Some(&suggestion_responses), false));
            } else {
                summary.push('.');
            }

            if !skipped.is_empty() {
                summary.push_str(&format!(
                    " Skipped {}: {}",
                    skipped.len(),
                    serde_json::to_string(&skipped).unwrap_or_default()
                ));
            }
            Ok(summary)
        },
    );
}

fn register_apply_paragraph_style(registry: &mut ToolRegistry) {
    registry.add(
        "applyParagraphStyle",
        "Applies paragraph-level formatting (alignment, spacing, heading styles) to paragraphs identified by a character range or by searching for text. Use namedStyleType to set heading levels (HEADING_1 through HEADING_6).",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "target": {
                    "anyOf": [
                        range_schema(),
                        text_find_schema(),
                        {
                            "type": "object",
                            "properties": {
                                "indexWithinParagraph": { "type": "integer", "minimum": 1 }
                            },
                            "required": ["indexWithinParagraph"],
                            "additionalProperties": false
                        }
                    ]
                },
                "style": paragraph_style_schema(),
                "tabId": { "type": "string" },
                "suggestMode": { "type": "boolean", "default": false }
            },
            "required": ["documentId", "target", "style"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let target = args.get("target").and_then(|v| v.as_object()).ok_or_else(|| ToolError::user("Missing target"))?;
            let style: ParagraphStyleArgs = serde_json::from_value(args.get("style").cloned().unwrap_or(Value::Null))
                .map_err(|e| ToolError::user(format!("Invalid paragraph style: {e}")))?;
            style.validate()?;
            let tab_id = args.get("tabId").and_then(|v| v.as_str());
            let suggest_mode = args.get("suggestMode").and_then(|v| v.as_bool()).unwrap_or(false);
            let docs = ctx.google().docs();

            let (start, end) = if let Some(find) = target.get("textToFind").and_then(|v| v.as_str()) {
                let instance = target.get("matchInstance").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
                let tr = find_text_range(&docs, &doc_id, find, instance, tab_id)
                    .await?
                    .ok_or_else(|| ToolError::user(format!("Could not find \"{find}\" in the document.")))?;
                let pr = get_paragraph_range(&docs, &doc_id, tr.start_index, tab_id)
                    .await?
                    .ok_or_else(|| ToolError::user("Found the text but could not determine the paragraph boundaries."))?;
                (pr.start_index, pr.end_index)
            } else if let Some(idx) = target.get("indexWithinParagraph").and_then(|v| v.as_i64()) {
                let pr = get_paragraph_range(&docs, &doc_id, idx, tab_id)
                    .await?
                    .ok_or_else(|| ToolError::user(format!("Could not find paragraph containing index {idx}.")))?;
                (pr.start_index, pr.end_index)
            } else {
                let s = target.get("startIndex").and_then(|v| v.as_i64()).ok_or_else(|| ToolError::user("Could not determine target paragraph range."))?;
                let e = target.get("endIndex").and_then(|v| v.as_i64()).ok_or_else(|| ToolError::user("Could not determine target paragraph range."))?;
                (s, e)
            };

            if end <= start {
                return Err(ToolError::user(format!("Invalid paragraph range: end index ({end}) must be greater than start index ({start}).")));
            }

            let Some(built) = build_update_paragraph_style_request(start, end, &style, tab_id) else {
                return Ok("No valid paragraph styling options were provided.".to_string());
            };
            if suggest_mode
                && let Some(problem) = validate_suggest_mode_requests(std::slice::from_ref(&built.request))
            {
                return Err(ToolError::user(problem));
            }
            let res = execute_batch_update(&docs, &doc_id, &[built.request], BatchUpdateOptions { suggest_mode }).await?;
            let base = format!(
                "Successfully applied paragraph styles ({}) to the paragraph{}",
                built.fields.join(", "),
                tab_id.map(|t| format!(" in tab {t}")).unwrap_or_default()
            );
            if suggest_mode {
                return Ok(format!(
                    "{base} as suggestions.{}",
                    suggest_mode_note(
                        res.get("commentUpdateState").and_then(|v| v.as_str()),
                        res.get("suggestionResponses").and_then(|v| v.as_array()).map(Vec::as_slice),
                        false
                    )
                ));
            }
            Ok(format!("{base}."))
        },
    );
}

fn register_update_table_cell_style(registry: &mut ToolRegistry) {
    registry.add(
        "updateTableCellStyle",
        "Applies cell-level formatting to a Google Docs table range, including background color, alignment, padding, and borders.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "tableId": { "type": "string", "minLength": 1 },
                "rowStart": { "type": "integer", "minimum": 0 },
                "rowEnd": { "type": "integer", "minimum": 0 },
                "columnStart": { "type": "integer", "minimum": 0 },
                "columnEnd": { "type": "integer", "minimum": 0 },
                "backgroundColor": { "type": "string" },
                "contentAlignment": { "type": "string", "enum": ["TOP", "MIDDLE", "BOTTOM"] },
                "paddingTopPt": { "type": "number", "minimum": 0 },
                "paddingBottomPt": { "type": "number", "minimum": 0 },
                "paddingLeftPt": { "type": "number", "minimum": 0 },
                "paddingRightPt": { "type": "number", "minimum": 0 },
                "tabId": { "type": "string" }
            },
            "required": ["documentId", "tableId", "rowStart", "rowEnd", "columnStart", "columnEnd"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let table_id = req_str(&args, "tableId")?.to_string();
            let r0 = args.get("rowStart").and_then(|v| v.as_i64()).ok_or_else(|| ToolError::user("Missing rowStart"))?;
            let r1 = args.get("rowEnd").and_then(|v| v.as_i64()).ok_or_else(|| ToolError::user("Missing rowEnd"))?;
            let c0 = args.get("columnStart").and_then(|v| v.as_i64()).ok_or_else(|| ToolError::user("Missing columnStart"))?;
            let c1 = args.get("columnEnd").and_then(|v| v.as_i64()).ok_or_else(|| ToolError::user("Missing columnEnd"))?;
            if r1 < r0 || c1 < c0 {
                return Err(ToolError::user("rowEnd >= rowStart and columnEnd >= columnStart required."));
            }
            let bg = match args.get("backgroundColor").and_then(|v| v.as_str()) {
                Some(hex) => {
                    if !validate_hex_color(hex) {
                        return Err(ToolError::user("Invalid hex color format (e.g., #D9E2F3)."));
                    }
                    hex_to_rgb_color(hex)
                }
                None => None,
            };
            let tab_id = args.get("tabId").and_then(|v| v.as_str());
            let docs = ctx.google().docs();
            let doc = docs
                .get(
                    &doc_id,
                    DocumentGetOptions {
                        include_tabs_content: tab_id.map(|_| true),
                        fields: Some(build_document_get_fields(TABLE_INDEX_BODY_FIELDS, tab_id)),
                        ..Default::default()
                    },
                )
                .await?;
            let table = get_table_by_id(&doc, &table_id, tab_id)
                .ok_or_else(|| ToolError::user(format!("Table \"{table_id}\" not found in document.")))?;
            let start = table.start_index.ok_or_else(|| ToolError::user(format!("Table \"{table_id}\" does not expose a valid table start index.")))?;
            if r1 >= table.row_count {
                return Err(ToolError::user(format!("rowEnd {r1} exceeds table row count {}.", table.row_count)));
            }
            if c1 >= table.column_count {
                return Err(ToolError::user(format!("columnEnd {c1} exceeds table column count {}.", table.column_count)));
            }

            let style = TableCellStyleArgs {
                row_span: Some(r1 - r0 + 1),
                column_span: Some(c1 - c0 + 1),
                background_color: bg,
                content_alignment: args.get("contentAlignment").and_then(|v| v.as_str()).map(ToString::to_string),
                padding_top_pt: args.get("paddingTopPt").and_then(|v| v.as_f64()),
                padding_bottom_pt: args.get("paddingBottomPt").and_then(|v| v.as_f64()),
                padding_left_pt: args.get("paddingLeftPt").and_then(|v| v.as_f64()),
                padding_right_pt: args.get("paddingRightPt").and_then(|v| v.as_f64()),
                ..Default::default()
            };
            let built = build_table_cell_style_request(start, r0, c0, &style, tab_id)
                .ok_or_else(|| ToolError::user("No table cell style options were provided."))?;
            execute_batch_update(&docs, &doc_id, &[built.request], BatchUpdateOptions::default()).await?;
            Ok(format!("Successfully updated table cell style ({}) for {table_id}.", built.fields.join(", ")))
        },
    );
}

fn register_update_table_borders(registry: &mut ToolRegistry) {
    let side_schema = json!({
        "type": "object",
        "properties": {
            "color": { "type": "string" },
            "widthPt": { "type": "number", "minimum": 0 },
            "dashStyle": { "type": "string", "enum": ["SOLID", "DASHED", "DOTTED"] }
        },
        "additionalProperties": false
    });
    registry.add(
        "updateTableBorders",
        "Applies table border styles to a Google Docs table range. Supports top/bottom/left/right borders across a cell range.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "tableId": { "type": "string", "minLength": 1 },
                "rowStart": { "type": "integer", "minimum": 0 },
                "rowEnd": { "type": "integer", "minimum": 0 },
                "columnStart": { "type": "integer", "minimum": 0 },
                "columnEnd": { "type": "integer", "minimum": 0 },
                "top": side_schema,
                "bottom": side_schema,
                "left": side_schema,
                "right": side_schema,
                "tabId": { "type": "string" }
            },
            "required": ["documentId", "tableId", "rowStart", "rowEnd", "columnStart", "columnEnd"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let table_id = req_str(&args, "tableId")?.to_string();
            let r0 = args.get("rowStart").and_then(|v| v.as_i64()).ok_or_else(|| ToolError::user("Missing rowStart"))?;
            let r1 = args.get("rowEnd").and_then(|v| v.as_i64()).ok_or_else(|| ToolError::user("Missing rowEnd"))?;
            let c0 = args.get("columnStart").and_then(|v| v.as_i64()).ok_or_else(|| ToolError::user("Missing columnStart"))?;
            let c1 = args.get("columnEnd").and_then(|v| v.as_i64()).ok_or_else(|| ToolError::user("Missing columnEnd"))?;
            if r1 < r0 || c1 < c0 {
                return Err(ToolError::user("rowEnd >= rowStart and columnEnd >= columnStart required."));
            }
            let tab_id = args.get("tabId").and_then(|v| v.as_str());
            let docs = ctx.google().docs();
            let doc = docs
                .get(
                    &doc_id,
                    DocumentGetOptions {
                        include_tabs_content: tab_id.map(|_| true),
                        fields: Some(build_document_get_fields(TABLE_INDEX_BODY_FIELDS, tab_id)),
                        ..Default::default()
                    },
                )
                .await?;
            let table = get_table_by_id(&doc, &table_id, tab_id)
                .ok_or_else(|| ToolError::user(format!("Table \"{table_id}\" not found in document.")))?;
            let start = table.start_index.ok_or_else(|| ToolError::user(format!("Table \"{table_id}\" does not expose a valid table start index.")))?;

            let make_side = |key: &str| -> ToolResult<Option<Value>> {
                let Some(obj) = args.get(key).and_then(|v| v.as_object()) else {
                    return Ok(None);
                };
                let hex = obj.get("color").and_then(|v| v.as_str()).unwrap_or("#000000");
                if !validate_hex_color(hex) {
                    return Err(ToolError::user(format!("Invalid hex color format: {hex}")));
                }
                let rgb = hex_to_rgb_color(hex).unwrap();
                let width = obj.get("widthPt").and_then(|v| v.as_f64()).unwrap_or(1.0);
                let dash = obj.get("dashStyle").and_then(|v| v.as_str()).unwrap_or("SOLID");
                Ok(Some(build_table_border(&rgb, width, dash)))
            };

            let style = TableCellStyleArgs {
                row_span: Some(r1 - r0 + 1),
                column_span: Some(c1 - c0 + 1),
                border_top: make_side("top")?,
                border_bottom: make_side("bottom")?,
                border_left: make_side("left")?,
                border_right: make_side("right")?,
                ..Default::default()
            };
            let built = build_table_cell_style_request(start, r0, c0, &style, tab_id)
                .ok_or_else(|| ToolError::user("No border style options were provided."))?;
            execute_batch_update(&docs, &doc_id, &[built.request], BatchUpdateOptions::default()).await?;
            Ok(format!("Successfully updated table borders ({}) for {table_id}.", built.fields.join(", ")))
        },
    );
}

fn register_update_table_column_width(registry: &mut ToolRegistry) {
    registry.add(
        "updateTableColumnWidth",
        "Sets fixed widths for one or more columns in an existing Google Docs table.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "tableId": { "type": "string", "minLength": 1 },
                "columnIndices": { "type": "array", "items": { "type": "integer", "minimum": 0 }, "minItems": 1 },
                "widthPt": { "type": "number", "minimum": 1 },
                "tabId": { "type": "string" }
            },
            "required": ["documentId", "tableId", "columnIndices", "widthPt"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let table_id = req_str(&args, "tableId")?.to_string();
            let col_indices: Vec<i64> = serde_json::from_value(args.get("columnIndices").cloned().unwrap_or(Value::Null))
                .map_err(|e| ToolError::user(format!("Invalid columnIndices: {e}")))?;
            let width_pt = args.get("widthPt").and_then(|v| v.as_f64()).filter(|&w| w >= 1.0).ok_or_else(|| ToolError::user("widthPt must be >= 1"))?;
            let tab_id = args.get("tabId").and_then(|v| v.as_str());
            let docs = ctx.google().docs();
            let doc = docs
                .get(
                    &doc_id,
                    DocumentGetOptions {
                        include_tabs_content: tab_id.map(|_| true),
                        fields: Some(build_document_get_fields(TABLE_INDEX_BODY_FIELDS, tab_id)),
                        ..Default::default()
                    },
                )
                .await?;
            let table = get_table_by_id(&doc, &table_id, tab_id)
                .ok_or_else(|| ToolError::user(format!("Table \"{table_id}\" not found in document.")))?;
            let start = table.start_index.ok_or_else(|| ToolError::user(format!("Table \"{table_id}\" does not expose a valid table start index.")))?;
            if col_indices.iter().any(|&idx| idx >= table.column_count) {
                return Err(ToolError::user(format!("One or more column indices exceed table {table_id} column count {}.", table.column_count)));
            }
            let req = build_table_column_width_request(start, &col_indices, width_pt, tab_id);
            execute_batch_update(&docs, &doc_id, &[req], BatchUpdateOptions::default()).await?;
            Ok(format!("Successfully updated width for {} column(s) in {table_id}.", col_indices.len()))
        },
    );
}

fn register_update_table_row_style(registry: &mut ToolRegistry) {
    registry.add(
        "updateTableRowStyle",
        "Applies row-level styling to a Google Docs table, including minimum row height and optional pinned header rows.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "tableId": { "type": "string", "minLength": 1 },
                "rowIndices": { "type": "array", "items": { "type": "integer", "minimum": 0 }, "minItems": 1 },
                "minRowHeightPt": { "type": "number", "minimum": 0 },
                "preventOverflow": { "type": "boolean" },
                "pinnedHeaderRowsCount": { "type": "integer", "minimum": 0 },
                "tabId": { "type": "string" }
            },
            "required": ["documentId", "tableId", "rowIndices"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let table_id = req_str(&args, "tableId")?.to_string();
            let row_indices: Vec<i64> = serde_json::from_value(args.get("rowIndices").cloned().unwrap_or(Value::Null))
                .map_err(|e| ToolError::user(format!("Invalid rowIndices: {e}")))?;
            let min_h = args.get("minRowHeightPt").and_then(|v| v.as_f64());
            let prevent = args.get("preventOverflow").and_then(|v| v.as_bool());
            let pinned = args.get("pinnedHeaderRowsCount").and_then(|v| v.as_i64());
            if min_h.is_none() && prevent.is_none() && pinned.is_none() {
                return Err(ToolError::user("At least one row style option must be provided."));
            }
            let tab_id = args.get("tabId").and_then(|v| v.as_str());
            let docs = ctx.google().docs();
            let doc = docs
                .get(
                    &doc_id,
                    DocumentGetOptions {
                        include_tabs_content: tab_id.map(|_| true),
                        fields: Some(build_document_get_fields(TABLE_INDEX_BODY_FIELDS, tab_id)),
                        ..Default::default()
                    },
                )
                .await?;
            let table = get_table_by_id(&doc, &table_id, tab_id)
                .ok_or_else(|| ToolError::user(format!("Table \"{table_id}\" not found in document.")))?;
            let start = table.start_index.ok_or_else(|| ToolError::user(format!("Table \"{table_id}\" does not expose a valid table start index.")))?;
            if row_indices.iter().any(|&idx| idx >= table.row_count) {
                return Err(ToolError::user(format!("One or more row indices exceed table {table_id} row count {}.", table.row_count)));
            }

            let mut reqs = Vec::new();
            if let Some(r) = build_table_row_style_request(start, &row_indices, min_h, prevent, tab_id) {
                reqs.push(r);
            }
            if let Some(p) = pinned {
                reqs.push(build_pin_table_header_rows_request(start, p, tab_id));
            }
            execute_batch_update(&docs, &doc_id, &reqs, BatchUpdateOptions::default()).await?;
            Ok(format!("Successfully updated row style for {table_id}."))
        },
    );
}
