use serde_json::{Value, json};

use crate::docs_helpers::{
    BatchUpdateOptions, execute_batch_update, find_tab_by_id, tab_body_end_index_fields,
    tab_body_range_fields,
};
use crate::error::{ToolError, ToolResult};
use crate::google::docs::DocumentGetOptions;
use crate::markdown::{InsertMarkdownOptions, format_insert_result, insert_markdown};
use crate::mcp::{ToolContext, ToolRegistry};
use crate::suggestions::suggest_mode_note;
use crate::types::document_id_prop;

pub fn register_utils_tools(registry: &mut ToolRegistry) {
    register_replace_document_with_markdown(registry);
    register_append_markdown(registry);
    register_replace_range_with_markdown(registry);
}

fn req_str<'a>(args: &'a Value, key: &str) -> ToolResult<&'a str> {
    args.get(key)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ToolError::user(format!("Missing required string parameter: {key}")))
}

fn register_append_markdown(registry: &mut ToolRegistry) {
    registry.add(
        "appendMarkdown",
        "Appends formatted content to the end of a document using markdown syntax. Supports headings, bold, italic, strikethrough, links, and bullet/numbered lists. Use this instead of appendText when you need formatting.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "markdown": { "type": "string", "minLength": 1, "description": "The markdown content to append." },
                "addNewlineIfNeeded": { "type": "boolean", "default": true, "description": "Add spacing before appended content if needed." },
                "tabId": { "type": "string", "description": "The ID of the specific tab to append to. If not specified, appends to the first tab." },
                "firstHeadingAsTitle": { "type": "boolean", "default": false, "description": "If true, the first H1 heading (# ...) in the markdown is styled as a Google Docs TITLE instead of Heading 1." },
                "suggestMode": { "type": "boolean", "default": false, "description": "When true, apply as pending suggestions for review instead of direct edits." }
            },
            "required": ["documentId", "markdown"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let markdown = req_str(&args, "markdown")?.to_string();
            let add_newline = args
                .get("addNewlineIfNeeded")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let tab_id = args.get("tabId").and_then(|v| v.as_str()).map(ToString::to_string);
            let first_heading_as_title = args
                .get("firstHeadingAsTitle")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let suggest_mode = args
                .get("suggestMode")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);

            let docs = ctx.google().docs();
            let doc = docs
                .get(
                    &doc_id,
                    DocumentGetOptions {
                        include_tabs_content: tab_id.as_ref().map(|_| true),
                        suggestions_view_mode: Some(if suggest_mode {
                            "SUGGESTIONS_INLINE".to_string()
                        } else {
                            "PREVIEW_WITHOUT_SUGGESTIONS".to_string()
                        }),
                        fields: Some(if tab_id.is_some() {
                            tab_body_end_index_fields()
                        } else {
                            "body(content(endIndex))".to_string()
                        }),
                        ..Default::default()
                    },
                )
                .await?;

            let body_content = if let Some(ref tid) = tab_id {
                let target_tab = find_tab_by_id(&doc, tid).ok_or_else(|| {
                    ToolError::user(format!("Tab with ID \"{tid}\" not found in document."))
                })?;
                let dt = target_tab.get("documentTab").ok_or_else(|| {
                    ToolError::user(format!(
                        "Tab \"{tid}\" does not have content (may not be a document tab)."
                    ))
                })?;
                dt.get("body").and_then(|b| b.get("content")).and_then(|c| c.as_array())
            } else {
                doc.get("body").and_then(|b| b.get("content")).and_then(|c| c.as_array())
            }
            .ok_or_else(|| ToolError::user("No content found in document/tab"))?;

            let mut start_index = body_content
                .last()
                .and_then(|e| e.get("endIndex"))
                .and_then(|v| v.as_i64())
                .unwrap_or(2)
                - 1;

            if add_newline && start_index > 1 {
                let mut loc = json!({ "index": start_index });
                if let Some(ref tid) = tab_id {
                    loc["tabId"] = json!(tid);
                }
                execute_batch_update(
                    &docs,
                    &doc_id,
                    &[json!({ "insertText": { "location": loc, "text": "\n\n" } })],
                    BatchUpdateOptions { suggest_mode },
                )
                .await?;
                start_index += 2;
            }

            let result = insert_markdown(
                &docs,
                &doc_id,
                &markdown,
                InsertMarkdownOptions {
                    start_index: Some(start_index),
                    tab_id,
                    first_heading_as_title,
                    suggest_mode,
                },
            )
            .await?;

            let summary = format_insert_result(&result);
            let mut msg = format!(
                "Successfully appended {} characters of markdown.\n\n{summary}",
                markdown.chars().count()
            );
            if suggest_mode {
                msg.push_str(&suggest_mode_note(
                    result.batch_update.comment_update_state.as_deref(),
                    Some(&result.batch_update.suggestion_responses),
                    false,
                ));
            }
            Ok(msg)
        },
    );
}

fn register_replace_document_with_markdown(registry: &mut ToolRegistry) {
    registry.add(
        "replaceDocumentWithMarkdown",
        "Replaces the entire document body with content parsed from markdown. Supports headings, bold, italic, strikethrough, links, and bullet/numbered lists. Use readDocument with format='markdown' first to get the current content, edit it, then call this tool to apply changes.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "markdown": { "type": "string", "minLength": 1, "maxLength": 500000, "description": "The markdown content to apply to the document." },
                "preserveTitle": { "type": "boolean", "default": false, "description": "If true, preserves the first heading/title and replaces content after it." },
                "tabId": { "type": "string", "description": "The ID of the specific tab to replace content in. If not specified, replaces content in the first tab." },
                "firstHeadingAsTitle": { "type": "boolean", "default": true, "description": "If true (default), the first H1 heading (# ...) in the markdown is styled as a Google Docs TITLE instead of Heading 1." },
                "suggestMode": { "type": "boolean", "default": false, "description": "When true, apply as pending suggestions for review instead of direct edits." }
            },
            "required": ["documentId", "markdown"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let markdown = req_str(&args, "markdown")?.to_string();
            if markdown.len() > 500_000 {
                return Err(ToolError::user("Markdown content exceeds maximum length of 500000 characters."));
            }
            let preserve_title = args
                .get("preserveTitle")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let tab_id = args.get("tabId").and_then(|v| v.as_str()).map(ToString::to_string);
            let first_heading_as_title = args
                .get("firstHeadingAsTitle")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let suggest_mode = args
                .get("suggestMode")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);

            let docs = ctx.google().docs();
            let doc = docs
                .get(
                    &doc_id,
                    DocumentGetOptions {
                        include_tabs_content: tab_id.as_ref().map(|_| true),
                        suggestions_view_mode: Some(if suggest_mode {
                            "SUGGESTIONS_INLINE".to_string()
                        } else {
                            "PREVIEW_WITHOUT_SUGGESTIONS".to_string()
                        }),
                        fields: Some(if tab_id.is_some() {
                            tab_body_range_fields()
                        } else {
                            "body(content(startIndex,endIndex))".to_string()
                        }),
                        ..Default::default()
                    },
                )
                .await?;

            let body_content = if let Some(ref tid) = tab_id {
                let target_tab = find_tab_by_id(&doc, tid).ok_or_else(|| {
                    ToolError::user(format!("Tab with ID \"{tid}\" not found in document."))
                })?;
                let dt = target_tab.get("documentTab").ok_or_else(|| {
                    ToolError::user(format!(
                        "Tab \"{tid}\" does not have content (may not be a document tab)."
                    ))
                })?;
                dt.get("body").and_then(|b| b.get("content")).and_then(|c| c.as_array())
            } else {
                doc.get("body").and_then(|b| b.get("content")).and_then(|c| c.as_array())
            }
            .ok_or_else(|| ToolError::user("No content found in document/tab"))?;

            let mut start_index = 1i64;
            let end_index = body_content
                .last()
                .and_then(|e| e.get("endIndex"))
                .and_then(|v| v.as_i64())
                .unwrap_or(2)
                - 1;

            if preserve_title {
                for el in body_content {
                    if el.get("paragraph").is_some()
                        && let Some(ei) = el.get("endIndex").and_then(|v| v.as_i64())
                    {
                        start_index = ei;
                        break;
                    }
                }
            }

            if end_index > start_index {
                let mut del_range = json!({ "startIndex": start_index, "endIndex": end_index });
                if let Some(ref tid) = tab_id {
                    del_range["tabId"] = json!(tid);
                }
                execute_batch_update(
                    &docs,
                    &doc_id,
                    &[json!({ "deleteContentRange": { "range": del_range } })],
                    BatchUpdateOptions { suggest_mode },
                )
                .await?;
            }

            if !suggest_mode {
                let doc_after = docs
                    .get(
                        &doc_id,
                        DocumentGetOptions {
                            include_tabs_content: tab_id.as_ref().map(|_| true),
                            suggestions_view_mode: Some("PREVIEW_WITHOUT_SUGGESTIONS".to_string()),
                            fields: Some(if tab_id.is_some() {
                                tab_body_range_fields()
                            } else {
                                "body(content(startIndex,endIndex))".to_string()
                            }),
                            ..Default::default()
                        },
                    )
                    .await?;

                let survivor_content = if let Some(ref tid) = tab_id {
                    find_tab_by_id(&doc_after, tid)
                        .and_then(|t| t.get("documentTab"))
                        .and_then(|dt| dt.get("body"))
                        .and_then(|b| b.get("content"))
                        .and_then(|c| c.as_array())
                } else {
                    doc_after
                        .get("body")
                        .and_then(|b| b.get("content"))
                        .and_then(|c| c.as_array())
                };
                let survivor_end = survivor_content
                    .and_then(|c| c.last())
                    .and_then(|e| e.get("endIndex"))
                    .and_then(|v| v.as_i64())
                    .unwrap_or(start_index + 1);

                let mut survivor_range = json!({ "startIndex": start_index, "endIndex": survivor_end });
                if let Some(ref tid) = tab_id {
                    survivor_range["tabId"] = json!(tid);
                }
                let cleanup = vec![
                    json!({ "deleteParagraphBullets": { "range": survivor_range } }),
                    json!({
                        "updateTextStyle": {
                            "range": survivor_range,
                            "textStyle": {
                                "underline": false,
                                "bold": false,
                                "italic": false,
                                "strikethrough": false,
                                "foregroundColor": {},
                                "backgroundColor": {}
                            },
                            "fields": "underline,bold,italic,strikethrough,foregroundColor,backgroundColor"
                        }
                    }),
                ];
                let _ = execute_batch_update(&docs, &doc_id, &cleanup, BatchUpdateOptions::default()).await;
            }

            let result = insert_markdown(
                &docs,
                &doc_id,
                &markdown,
                InsertMarkdownOptions {
                    start_index: Some(start_index),
                    tab_id,
                    first_heading_as_title,
                    suggest_mode,
                },
            )
            .await?;

            let summary = format_insert_result(&result);
            let mut msg = format!(
                "Successfully replaced document content with {} characters of markdown.\n\n{summary}",
                markdown.chars().count()
            );
            if suggest_mode {
                msg.push_str(&suggest_mode_note(
                    result.batch_update.comment_update_state.as_deref(),
                    Some(&result.batch_update.suggestion_responses),
                    false,
                ));
            }
            Ok(msg)
        },
    );
}

fn register_replace_range_with_markdown(registry: &mut ToolRegistry) {
    registry.add(
        "replaceRangeWithMarkdown",
        "Replaces a specific character range in a document with formatted markdown content. Use readDocument with format='json' to determine the start and end indices of the content you want to replace. Supports headings, bold, italic, strikethrough, links, bullet/numbered lists, code blocks, horizontal rules, and tables.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "startIndex": { "type": "integer", "minimum": 1, "description": "1-based character index where the replacement range begins (inclusive)." },
                "endIndex": { "type": "integer", "minimum": 1, "description": "1-based character index where the replacement range ends (exclusive)." },
                "markdown": { "type": "string", "minLength": 1, "description": "The markdown content to insert in place of the deleted range." },
                "tabId": { "type": "string", "description": "The ID of the specific tab to modify. If not specified, modifies the first tab." },
                "suggestMode": { "type": "boolean", "default": false, "description": "When true, apply as pending suggestions for review instead of direct edits." }
            },
            "required": ["documentId", "startIndex", "endIndex", "markdown"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let start_index = args
                .get("startIndex")
                .and_then(|v| v.as_i64())
                .ok_or_else(|| ToolError::user("Missing startIndex"))?;
            let end_index = args
                .get("endIndex")
                .and_then(|v| v.as_i64())
                .ok_or_else(|| ToolError::user("Missing endIndex"))?;
            if start_index < 1 || end_index <= start_index {
                return Err(ToolError::user("endIndex must be greater than startIndex (and startIndex >= 1)."));
            }
            let markdown = req_str(&args, "markdown")?.to_string();
            let tab_id = args.get("tabId").and_then(|v| v.as_str()).map(ToString::to_string);
            let suggest_mode = args
                .get("suggestMode")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);

            let docs = ctx.google().docs();
            let mut del_range = json!({ "startIndex": start_index, "endIndex": end_index });
            if let Some(ref tid) = tab_id {
                del_range["tabId"] = json!(tid);
            }
            execute_batch_update(
                &docs,
                &doc_id,
                &[json!({ "deleteContentRange": { "range": del_range } })],
                BatchUpdateOptions { suggest_mode },
            )
            .await?;

            let result = insert_markdown(
                &docs,
                &doc_id,
                &markdown,
                InsertMarkdownOptions {
                    start_index: Some(start_index),
                    tab_id,
                    first_heading_as_title: false,
                    suggest_mode,
                },
            )
            .await?;

            let summary = format_insert_result(&result);
            let mut msg = format!(
                "Successfully replaced range {start_index}-{end_index} with {} characters of markdown.\n\n{summary}",
                markdown.chars().count()
            );
            if suggest_mode {
                msg.push_str(&suggest_mode_note(
                    result.batch_update.comment_update_state.as_deref(),
                    Some(&result.batch_update.suggestion_responses),
                    false,
                ));
            }
            Ok(msg)
        },
    );
}
