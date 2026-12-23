use serde_json::{Value, json};

use crate::docs_helpers::{
    BatchUpdateOptions, build_tabs_field_mask, build_update_text_style_request,
    execute_batch_update, find_elements, find_tab_by_id, find_text_range, get_all_tabs,
    get_document_tab, get_tab_text_length, tab_body_end_index_fields, tab_list_fields,
    tab_list_with_content_fields, utf16_len,
};
use crate::error::{ToolError, ToolResult};
use crate::google::docs::DocumentGetOptions;
use crate::markdown::docs_json_to_markdown;
use crate::mcp::{ToolContext, ToolRegistry};
use crate::suggestions::{
    fetch_doc_suggestions, suggest_mode_note, validate_suggest_mode_requests,
};
use crate::types::{
    TextStyleArgs, document_id_prop, range_schema, text_find_schema, text_style_schema,
};

pub fn register(registry: &mut ToolRegistry) {
    register_read_document(registry);
    register_list_tabs(registry);
    register_rename_tab(registry);
    register_add_tab(registry);
    register_append_text(registry);
    register_insert_text(registry);
    register_delete_range(registry);
    register_modify_text(registry);
    register_find_and_replace(registry);
    register_find_element(registry);
    register_list_suggestions(registry);
    register_manage_suggestions(registry);
}

fn req_str<'a>(args: &'a Value, key: &str) -> ToolResult<&'a str> {
    args.get(key)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ToolError::user(format!("Missing required string parameter: {key}")))
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

fn register_read_document(registry: &mut ToolRegistry) {
    registry.add(
        "readDocument",
        "Reads the content of a Google Document. Returns plain text by default. Use format='markdown' to get formatted content suitable for editing and re-uploading with replaceDocumentWithMarkdown, or format='json' for the raw document structure.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "format": {
                    "type": "string",
                    "enum": ["text", "json", "markdown"],
                    "default": "text",
                    "description": "Output format: 'text' (plain text), 'json' (raw API structure, complex), 'markdown' (experimental conversion)."
                },
                "maxLength": { "type": "number", "description": "Maximum character limit for text output." },
                "tabId": { "type": "string", "description": "The ID of the specific tab to read. If not specified, reads the first tab." },
                "suggestionsViewMode": {
                    "type": "string",
                    "enum": ["DEFAULT", "SUGGESTIONS_INLINE", "PREVIEW_SUGGESTIONS_ACCEPTED", "PREVIEW_WITHOUT_SUGGESTIONS"],
                    "default": "PREVIEW_WITHOUT_SUGGESTIONS",
                    "description": "How to render suggestions."
                }
            },
            "required": ["documentId"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let format = args.get("format").and_then(|v| v.as_str()).unwrap_or("text");
            let max_length = args
                .get("maxLength")
                .and_then(|v| v.as_u64())
                .map(|n| n as usize);
            let tab_id = args.get("tabId").and_then(|v| v.as_str());
            let svm = args
                .get("suggestionsViewMode")
                .and_then(|v| v.as_str())
                .unwrap_or("PREVIEW_WITHOUT_SUGGESTIONS");

            let docs = ctx.google().docs();
            let needs_tabs = tab_id.is_some();
            let fields = if needs_tabs {
                format!(
                    "title,documentId,{}",
                    build_tabs_field_mask("documentTab(body,documentStyle,namedStyles,lists)")
                )
            } else if format == "json" || format == "markdown" {
                "*".to_string()
            } else {
                "body(content(paragraph(elements(textRun(content))),table(tableRows(tableCells(content(paragraph(elements(textRun(content)))))))))".to_string()
            };

            let res = docs
                .get(
                    &doc_id,
                    DocumentGetOptions {
                        include_tabs_content: needs_tabs.then_some(true),
                        suggestions_view_mode: Some(svm.to_string()),
                        fields: Some(fields),
                        ..Default::default()
                    },
                )
                .await;

            let doc = match res {
                Ok(d) => d,
                Err(err) => {
                    if err.status == Some(404) {
                        return Err(ToolError::user(format!("Doc not found (ID: {doc_id}).")));
                    }
                    if err.status == Some(403) && format == "text" {
                        if let Ok((bytes, _)) = ctx
                            .google()
                            .drive()
                            .files_export(&doc_id, "text/plain")
                            .await
                        {
                            let text = String::from_utf8_lossy(&bytes).to_string();
                            if text.trim().is_empty() {
                                return Ok("Document found, but appears empty.".to_string());
                            }
                            let total = text.chars().count();
                            if let Some(max) = max_length
                                && total > max
                            {
                                return Ok(format!(
                                    "Content (truncated to {max} chars of {total} total):\n---\n{}\n\n... [Document continues. Use maxLength parameter to adjust limit or remove it to get full content.]",
                                    truncate_chars(&text, max)
                                ));
                            }
                            return Ok(format!("Content ({total} characters):\n---\n{text}"));
                        }
                        return Err(ToolError::user(format!(
                            "Permission denied for doc (ID: {doc_id}). The Google Docs API may be restricted by your Workspace admin."
                        )));
                    }
                    if err.status == Some(403) {
                        return Err(ToolError::user(format!(
                            "Permission denied for doc (ID: {doc_id}). The Google Docs API may be restricted by your Workspace admin."
                        )));
                    }
                    return Err(ToolError::user(format!(
                        "Failed to read doc: {}{}",
                        err.message,
                        err.status.map(|c| format!(" (Code: {c})")).unwrap_or_default()
                    )));
                }
            };

            let content_source = if let Some(tid) = tab_id {
                let target_tab = find_tab_by_id(&doc, tid).ok_or_else(|| {
                    ToolError::user(format!("Tab with ID \"{tid}\" not found in document."))
                })?;
                let dt = target_tab.get("documentTab").ok_or_else(|| {
                    ToolError::user(format!(
                        "Tab \"{tid}\" does not have content (may not be a document tab)."
                    ))
                })?;
                json!({ "body": dt.get("body"), "lists": dt.get("lists") })
            } else {
                doc
            };

            if format == "json" {
                let s = serde_json::to_string_pretty(&content_source).unwrap_or_default();
                let total = s.chars().count();
                if let Some(max) = max_length
                    && total > max
                {
                    return Ok(format!(
                        "{}\n... [JSON truncated: {total} total chars]",
                        truncate_chars(&s, max)
                    ));
                }
                return Ok(s);
            }

            if format == "markdown" {
                let md = docs_json_to_markdown(&content_source);
                let total = md.chars().count();
                if let Some(max) = max_length
                    && total > max
                {
                    return Ok(format!(
                        "{}\n\n... [Markdown truncated to {max} chars of {total} total. Use maxLength parameter to adjust limit or remove it to get full content.]",
                        truncate_chars(&md, max)
                    ));
                }
                return Ok(md);
            }

            // Plain text extraction
            let mut text_content = String::new();
            fn extract_elements(elements: &[Value], out: &mut String) {
                for el in elements {
                    if let Some(pes) = el
                        .get("paragraph")
                        .and_then(|p| p.get("elements"))
                        .and_then(|e| e.as_array())
                    {
                        for pe in pes {
                            if let Some(c) = pe
                                .get("textRun")
                                .and_then(|tr| tr.get("content"))
                                .and_then(|v| v.as_str())
                            {
                                out.push_str(c);
                            }
                        }
                    }
                    if let Some(rows) = el
                        .get("table")
                        .and_then(|t| t.get("tableRows"))
                        .and_then(|r| r.as_array())
                    {
                        for row in rows {
                            if let Some(cells) = row.get("tableCells").and_then(|c| c.as_array()) {
                                for cell in cells {
                                    if let Some(cc) = cell.get("content").and_then(|c| c.as_array())
                                    {
                                        extract_elements(cc, out);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if let Some(arr) = content_source
                .get("body")
                .and_then(|b| b.get("content"))
                .and_then(|c| c.as_array())
            {
                extract_elements(arr, &mut text_content);
            }

            if text_content.trim().is_empty() {
                return Ok("Document found, but appears empty.".to_string());
            }

            let total = text_content.chars().count();
            if let Some(max) = max_length
                && total > max
            {
                return Ok(format!(
                    "Content (truncated to {max} chars of {total} total):\n---\n{}\n\n... [Document continues for {} more characters. Use maxLength parameter to adjust limit or remove it to get full content.]",
                    truncate_chars(&text_content, max),
                    total - max
                ));
            }

            Ok(format!("Content ({total} characters):\n---\n{text_content}"))
        },
    );
}

fn register_list_tabs(registry: &mut ToolRegistry) {
    registry.add(
        "listTabs",
        "Lists all tabs in a document with their IDs and hierarchy. Use the returned tab IDs with other tools' tabId parameter to target a specific tab.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "includeContent": {
                    "type": "boolean",
                    "default": false,
                    "description": "Whether to include a content summary for each tab (character count)."
                }
            },
            "required": ["documentId"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let include_content = args
                .get("includeContent")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);

            let doc = ctx
                .google()
                .docs()
                .get(
                    &doc_id,
                    DocumentGetOptions {
                        include_tabs_content: Some(true),
                        fields: Some(if include_content {
                            tab_list_with_content_fields()
                        } else {
                            tab_list_fields()
                        }),
                        ..Default::default()
                    },
                )
                .await
                .map_err(|e| {
                    if e.status == Some(404) {
                        ToolError::user(format!("Document not found (ID: {doc_id})."))
                    } else if e.status == Some(403) {
                        ToolError::user(format!("Permission denied for document (ID: {doc_id})."))
                    } else {
                        ToolError::user(format!("Failed to list tabs: {}", e.message))
                    }
                })?;

            let doc_title = doc
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("Untitled Document");
            let tabs: Vec<Value> = get_all_tabs(&doc)
                .into_iter()
                .map(|twl| {
                    let tp = twl.tab.get("tabProperties");
                    let mut obj = json!({
                        "id": tp.and_then(|p| p.get("tabId")).cloned().unwrap_or(Value::Null),
                        "title": tp.and_then(|p| p.get("title")).cloned().unwrap_or(Value::Null),
                        "index": tp.and_then(|p| p.get("index")).cloned().unwrap_or(Value::Null),
                    });
                    if let Some(pid) = tp.and_then(|p| p.get("parentTabId")).filter(|v| !v.is_null())
                    {
                        obj["parentTabId"] = pid.clone();
                    }
                    if include_content
                        && let Some(dt) = twl.tab.get("documentTab")
                    {
                        obj["characterCount"] = json!(get_tab_text_length(dt));
                    }
                    obj
                })
                .collect();

            Ok(serde_json::to_string_pretty(&json!({
                "documentTitle": doc_title,
                "tabs": tabs
            }))
            .unwrap())
        },
    );
}

fn register_add_tab(registry: &mut ToolRegistry) {
    registry.add(
        "addTab",
        "Adds a new tab to a Google Docs document. Optionally set the tab title, position, parent tab (for nesting), and icon emoji. Returns the new tab's ID and properties.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "title": { "type": "string", "description": "The title for the new tab." },
                "parentTabId": { "type": "string", "description": "The ID of an existing tab to nest this new tab under as a child." },
                "index": { "type": "integer", "minimum": 0, "description": "The zero-based position among sibling tabs." },
                "iconEmoji": { "type": "string", "description": "An emoji to display as the tab icon (e.g., \"📋\")." }
            },
            "required": ["documentId"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let docs = ctx.google().docs();

            if let Some(parent_id) = args.get("parentTabId").and_then(|v| v.as_str()) {
                get_document_tab(&docs, &doc_id, parent_id, "documentTab(body(content(endIndex)))")
                    .await?;
            }

            let mut props = serde_json::Map::new();
            for key in ["title", "parentTabId", "index", "iconEmoji"] {
                if let Some(v) = args.get(key).filter(|v| !v.is_null()) {
                    props.insert(key.into(), v.clone());
                }
            }

            let resp = execute_batch_update(
                &docs,
                &doc_id,
                &[json!({ "addDocumentTab": { "tabProperties": Value::Object(props) } })],
                BatchUpdateOptions::default(),
            )
            .await?;

            if let Some(new_props) = resp
                .get("replies")
                .and_then(|r| r.get(0))
                .and_then(|r| r.get("addDocumentTab"))
                .and_then(|a| a.get("tabProperties"))
            {
                let title_str = new_props
                    .get("title")
                    .and_then(|v| v.as_str())
                    .unwrap_or("(untitled)");
                return Ok(serde_json::to_string_pretty(&json!({
                    "message": format!("Successfully added new tab \"{title_str}\""),
                    "tabId": new_props.get("tabId"),
                    "title": new_props.get("title"),
                    "index": new_props.get("index"),
                    "parentTabId": new_props.get("parentTabId"),
                    "nestingLevel": new_props.get("nestingLevel"),
                }))
                .unwrap());
            }

            Ok("Tab created successfully, but could not retrieve the new tab details.".to_string())
        },
    );
}

fn register_rename_tab(registry: &mut ToolRegistry) {
    registry.add(
        "renameTab",
        "Renames a tab in a Google Docs document. Use listDocumentTabs to get tab IDs first.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "tabId": { "type": "string", "description": "The ID of the tab to rename." },
                "newTitle": { "type": "string", "minLength": 1, "description": "The new title for the tab." }
            },
            "required": ["documentId", "tabId", "newTitle"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let tab_id = req_str(&args, "tabId")?.to_string();
            let new_title = req_str(&args, "newTitle")?.to_string();
            let docs = ctx.google().docs();

            get_document_tab(&docs, &doc_id, &tab_id, "documentTab(body(content(endIndex)))")
                .await?;
            execute_batch_update(
                &docs,
                &doc_id,
                &[json!({
                    "updateDocumentTabProperties": {
                        "tabProperties": { "tabId": tab_id, "title": new_title },
                        "fields": "title"
                    }
                })],
                BatchUpdateOptions::default(),
            )
            .await?;

            Ok(format!(
                "Successfully renamed tab \"{tab_id}\" to \"{new_title}\"."
            ))
        },
    );
}

fn register_append_text(registry: &mut ToolRegistry) {
    registry.add(
        "appendText",
        "Appends plain text to the end of a document. For formatted content, use appendMarkdown instead.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "text": { "type": "string", "minLength": 1, "description": "The plain text to append to the end of the document." },
                "addNewlineIfNeeded": { "type": "boolean", "default": true, "description": "Automatically add a newline before the appended text if the doc doesn't end with one." },
                "tabId": { "type": "string", "description": "The ID of the specific tab to append to." },
                "suggestMode": { "type": "boolean", "default": false, "description": "When true, append as a pending suggestion for review instead of a direct edit." }
            },
            "required": ["documentId", "text"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let text = req_str(&args, "text")?.to_string();
            let add_nl = args
                .get("addNewlineIfNeeded")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let tab_id = args.get("tabId").and_then(|v| v.as_str()).map(ToString::to_string);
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
                            "body(content(endIndex)),documentStyle(pageSize)".to_string()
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
            };

            let end_index = body_content
                .and_then(|c| c.last())
                .and_then(|e| e.get("endIndex"))
                .and_then(|v| v.as_i64())
                .map(|e| (e - 1).max(1))
                .unwrap_or(1);

            let text_to_insert = if add_nl && end_index > 1 {
                format!("\n{text}")
            } else {
                text
            };

            let mut loc = json!({ "index": end_index });
            if let Some(ref tid) = tab_id {
                loc["tabId"] = json!(tid);
            }
            let req = json!({ "insertText": { "location": loc, "text": text_to_insert } });
            if suggest_mode
                && let Some(problem) = validate_suggest_mode_requests(std::slice::from_ref(&req))
            {
                return Err(ToolError::user(problem));
            }

            let res = execute_batch_update(&docs, &doc_id, &[req], BatchUpdateOptions { suggest_mode }).await?;
            let tab_part = tab_id
                .as_deref()
                .map(|t| format!("tab {t} in "))
                .unwrap_or_default();
            let base = format!("Successfully appended text to {tab_part}document {doc_id}");
            if suggest_mode {
                return Ok(format!(
                    "{base} as a suggestion.{}",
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

fn register_insert_text(registry: &mut ToolRegistry) {
    registry.add(
        "insertText",
        "Inserts text at a specific character index within a document. Use readDocument with format='json' to determine the correct index.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "text": { "type": "string", "minLength": 1, "description": "The text to insert." },
                "index": { "type": "integer", "minimum": 1, "description": "1-based character index within the document body." },
                "tabId": { "type": "string", "description": "The ID of the specific tab to insert into." },
                "suggestMode": { "type": "boolean", "default": false, "description": "When true, insert as a pending suggestion for review instead of a direct edit." }
            },
            "required": ["documentId", "text", "index"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let text = req_str(&args, "text")?.to_string();
            let index = args
                .get("index")
                .and_then(|v| v.as_i64())
                .filter(|&i| i >= 1)
                .ok_or_else(|| ToolError::user("index must be an integer >= 1"))?;
            let tab_id = args.get("tabId").and_then(|v| v.as_str()).map(ToString::to_string);
            let suggest_mode = args
                .get("suggestMode")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);

            let docs = ctx.google().docs();
            if let Some(ref tid) = tab_id {
                get_document_tab(&docs, &doc_id, tid, "documentTab(body(content(endIndex)))").await?;
            }

            let mut loc = json!({ "index": index });
            if let Some(ref tid) = tab_id {
                loc["tabId"] = json!(tid);
            }
            let req = json!({ "insertText": { "location": loc, "text": text } });
            if suggest_mode
                && let Some(problem) = validate_suggest_mode_requests(std::slice::from_ref(&req))
            {
                return Err(ToolError::user(problem));
            }
            let res = execute_batch_update(&docs, &doc_id, &[req], BatchUpdateOptions { suggest_mode }).await?;
            let tab_part = tab_id
                .as_deref()
                .map(|t| format!(" in tab {t}"))
                .unwrap_or_default();
            if suggest_mode {
                return Ok(format!(
                    "Successfully inserted text at index {index}{tab_part} as a suggestion.{}",
                    suggest_mode_note(
                        res.get("commentUpdateState").and_then(|v| v.as_str()),
                        res.get("suggestionResponses").and_then(|v| v.as_array()).map(Vec::as_slice),
                        false
                    )
                ));
            }
            Ok(format!("Successfully inserted text at index {index}{tab_part}."))
        },
    );
}

fn register_delete_range(registry: &mut ToolRegistry) {
    registry.add(
        "deleteRange",
        "Deletes content within a character range [startIndex, endIndex) from a document. Use readDocument with format='json' to determine index positions.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "startIndex": { "type": "integer", "minimum": 1, "description": "1-based start index (inclusive)." },
                "endIndex": { "type": "integer", "minimum": 1, "description": "1-based end index (exclusive)." },
                "tabId": { "type": "string", "description": "The ID of the specific tab to delete from." },
                "suggestMode": { "type": "boolean", "default": false, "description": "When true, propose the deletion as a pending suggestion." }
            },
            "required": ["documentId", "startIndex", "endIndex"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let start_index = args.get("startIndex").and_then(|v| v.as_i64()).ok_or_else(|| ToolError::user("Missing startIndex"))?;
            let end_index = args.get("endIndex").and_then(|v| v.as_i64()).ok_or_else(|| ToolError::user("Missing endIndex"))?;
            if start_index < 1 || end_index <= start_index {
                return Err(ToolError::user("End index must be greater than start index for deletion."));
            }
            let tab_id = args.get("tabId").and_then(|v| v.as_str()).map(ToString::to_string);
            let suggest_mode = args.get("suggestMode").and_then(|v| v.as_bool()).unwrap_or(false);

            let docs = ctx.google().docs();
            if let Some(ref tid) = tab_id {
                get_document_tab(&docs, &doc_id, tid, "documentTab(body(content(endIndex)))").await?;
            }

            let mut range = json!({ "startIndex": start_index, "endIndex": end_index });
            if let Some(ref tid) = tab_id {
                range["tabId"] = json!(tid);
            }
            let req = json!({ "deleteContentRange": { "range": range } });
            if suggest_mode
                && let Some(problem) = validate_suggest_mode_requests(std::slice::from_ref(&req))
            {
                return Err(ToolError::user(problem));
            }

            let res = execute_batch_update(&docs, &doc_id, &[req], BatchUpdateOptions { suggest_mode }).await?;
            let tab_part = tab_id.as_deref().map(|t| format!(" in tab {t}")).unwrap_or_default();
            let base = format!("Successfully deleted content in range {start_index}-{end_index}{tab_part}");
            if suggest_mode {
                return Ok(format!(
                    "{base} as a suggestion.{}",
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

fn register_modify_text(registry: &mut ToolRegistry) {
    registry.add(
        "modifyText",
        "Combines text replacement/insertion and formatting in one atomic operation. Can insert text at a position, replace a range or found text, apply formatting, or any combination. Use readGoogleDoc with format='json' to determine indices.",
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
                                "insertionIndex": { "type": "integer", "minimum": 1, "description": "Index to insert at (1-based)." }
                            },
                            "required": ["insertionIndex"],
                            "additionalProperties": false
                        }
                    ],
                    "description": "Target by range indices, text search, or insertion index."
                },
                "text": { "type": "string", "description": "New text to insert or replace with." },
                "style": text_style_schema(),
                "tabId": { "type": "string", "description": "The ID of the specific tab to operate on." },
                "suggestMode": { "type": "boolean", "default": false, "description": "When true, apply as pending suggestions." }
            },
            "required": ["documentId", "target"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let target = args
                .get("target")
                .and_then(|v| v.as_object())
                .ok_or_else(|| ToolError::user("Missing target object"))?;
            let text = args.get("text").and_then(|v| v.as_str()).map(ToString::to_string);
            let style: Option<TextStyleArgs> = match args.get("style").filter(|v| !v.is_null()) {
                Some(v) => Some(serde_json::from_value(v.clone()).map_err(|e| ToolError::user(format!("Invalid style: {e}")))?),
                None => None,
            };
            if text.is_none() && style.is_none() {
                return Err(ToolError::user("At least one of text or style must be provided."));
            }
            if target.contains_key("insertionIndex") && text.is_none() {
                return Err(ToolError::user("text is required when using insertionIndex target (no existing range to format)."));
            }

            let tab_id = args.get("tabId").and_then(|v| v.as_str()).map(ToString::to_string);
            let suggest_mode = args.get("suggestMode").and_then(|v| v.as_bool()).unwrap_or(false);
            let docs = ctx.google().docs();

            if let Some(ref tid) = tab_id {
                get_document_tab(&docs, &doc_id, tid, "documentTab(body(content(endIndex)))").await?;
            }

            let (mut start_index, end_index) = if let Some(ins) = target.get("insertionIndex").and_then(|v| v.as_i64()) {
                (ins, None)
            } else if let Some(find) = target.get("textToFind").and_then(|v| v.as_str()) {
                let instance = target.get("matchInstance").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
                let range = find_text_range(&docs, &doc_id, find, instance, tab_id.as_deref())
                    .await?
                    .ok_or_else(|| {
                        ToolError::user(format!(
                            "Could not find instance {instance} of text \"{find}\"{}.",
                            tab_id.as_deref().map(|t| format!(" in tab {t}")).unwrap_or_default()
                        ))
                    })?;
                (range.start_index, Some(range.end_index))
            } else {
                let s = target.get("startIndex").and_then(|v| v.as_i64()).ok_or_else(|| ToolError::user("Invalid target: missing startIndex"))?;
                let e = target.get("endIndex").and_then(|v| v.as_i64()).ok_or_else(|| ToolError::user("Invalid target: missing endIndex"))?;
                if e <= s {
                    return Err(ToolError::user("endIndex must be greater than startIndex"));
                }
                (s, Some(e))
            };

            if start_index < 1 {
                start_index = 1;
            }

            let mut requests = Vec::new();
            if let (Some(e), Some(_)) = (end_index, &text) {
                let mut range = json!({ "startIndex": start_index, "endIndex": e });
                if let Some(ref tid) = tab_id {
                    range["tabId"] = json!(tid);
                }
                requests.push(json!({ "deleteContentRange": { "range": range } }));
            }
            if let Some(ref t) = text {
                let mut loc = json!({ "index": start_index });
                if let Some(ref tid) = tab_id {
                    loc["tabId"] = json!(tid);
                }
                requests.push(json!({ "insertText": { "location": loc, "text": t } }));
            }
            if let Some(ref st) = style {
                let fmt_end = if let Some(ref t) = text {
                    start_index + utf16_len(t)
                } else if let Some(e) = end_index {
                    e
                } else {
                    start_index
                };
                if fmt_end > start_index
                    && let Some(built) = build_update_text_style_request(start_index, fmt_end, st, tab_id.as_deref())?
                {
                    requests.push(built.request);
                }
            }

            if requests.is_empty() {
                return Ok("No operations to perform.".to_string());
            }

            if suggest_mode
                && let Some(problem) = validate_suggest_mode_requests(&requests)
            {
                return Err(ToolError::user(problem));
            }
            let res = execute_batch_update(&docs, &doc_id, &requests, BatchUpdateOptions { suggest_mode }).await?;

            let mut actions = Vec::new();
            if end_index.is_some() && text.is_some() {
                actions.push("replaced text");
            } else if text.is_some() {
                actions.push("inserted text");
            }
            if style.is_some() {
                actions.push("applied formatting");
            }
            let display_end = end_index.unwrap_or_else(|| start_index + text.as_deref().map(utf16_len).unwrap_or(0));
            let tab_part = tab_id.as_deref().map(|t| format!(" in tab {t}")).unwrap_or_default();
            let base = format!("Successfully {} at range {start_index}-{display_end}{tab_part}", actions.join(" and "));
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

fn register_find_and_replace(registry: &mut ToolRegistry) {
    registry.add(
        "findAndReplace",
        "Replaces all occurrences of a text string throughout the document (or a specific tab). Returns the number of replacements made. Use an empty replaceText to delete all matches.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "findText": { "type": "string", "minLength": 1, "description": "The text to search for in the document." },
                "replaceText": { "type": "string", "description": "The replacement text. Use an empty string to delete all occurrences." },
                "matchCase": { "type": "boolean", "description": "Whether the search should be case-sensitive. Defaults to false." },
                "tabId": { "type": "string", "description": "Scope replacement to a specific tab. If omitted, replaces across all tabs." },
                "suggestMode": { "type": "boolean", "default": false, "description": "When true, propose replacements as pending suggestions." }
            },
            "required": ["documentId", "findText", "replaceText"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let find_text = req_str(&args, "findText")?.to_string();
            let replace_text = args
                .get("replaceText")
                .and_then(|v| v.as_str())
                .ok_or_else(|| ToolError::user("Missing replaceText"))?
                .to_string();
            let match_case = args.get("matchCase").and_then(|v| v.as_bool()).unwrap_or(false);
            let tab_id = args.get("tabId").and_then(|v| v.as_str());
            let suggest_mode = args.get("suggestMode").and_then(|v| v.as_bool()).unwrap_or(false);

            let mut body = json!({
                "containsText": { "text": find_text, "matchCase": match_case },
                "replaceText": replace_text
            });
            if let Some(tid) = tab_id {
                body["tabsCriteria"] = json!({ "tabIds": [tid] });
            }
            let req = json!({ "replaceAllText": body });
            if suggest_mode
                && let Some(problem) = validate_suggest_mode_requests(std::slice::from_ref(&req))
            {
                return Err(ToolError::user(problem));
            }
            let res = execute_batch_update(&ctx.google().docs(), &doc_id, &[req], BatchUpdateOptions { suggest_mode }).await?;
            let changed = res
                .get("replies")
                .and_then(|r| r.get(0))
                .and_then(|r| r.get("replaceAllText"))
                .and_then(|ra| ra.get("occurrencesChanged"))
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let base = format!("Replaced {changed} occurrence(s) of \"{find_text}\" with \"{replace_text}\"");
            if suggest_mode {
                return Ok(format!(
                    "{base} as suggestions.{}",
                    suggest_mode_note(
                        res.get("commentUpdateState").and_then(|v| v.as_str()),
                        res.get("suggestionResponses").and_then(|v| v.as_array()).map(Vec::as_slice),
                        changed == 0
                    )
                ));
            }
            Ok(format!("{base}."))
        },
    );
}

fn register_find_element(registry: &mut ToolRegistry) {
    registry.add(
        "findElement",
        "Locates elements in a Google Document. With textQuery, returns the document index range (startIndex/endIndex) of every non-overlapping occurrence of the text. With elementType \"paragraph\" or \"table\", lists those elements with their ranges and a text preview. At least one of textQuery or elementType is required.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "textQuery": { "type": "string", "minLength": 1, "description": "Exact text to locate." },
                "elementType": { "type": "string", "enum": ["paragraph", "table", "list", "image"], "description": "List structural elements of this type." }
            },
            "required": ["documentId"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let text_query = args.get("textQuery").and_then(|v| v.as_str()).filter(|q| !q.is_empty());
            let element_type = args.get("elementType").and_then(|v| v.as_str());

            let found = find_elements(&ctx.google().docs(), &doc_id, text_query, element_type).await?;
            if found.is_empty() {
                return Ok(format!(
                    "No matching elements found (textQuery={}, elementType={}).",
                    text_query.unwrap_or("none"),
                    element_type.unwrap_or("none")
                ));
            }
            Ok(serde_json::to_string_pretty(&json!({
                "count": found.len(),
                "elements": found
            }))
            .unwrap())
        },
    );
}

fn register_list_suggestions(registry: &mut ToolRegistry) {
    registry.add(
        "listSuggestions",
        "Lists pending suggestion threads in a Google Doc, with the suggestion IDs needed for manageSuggestions (accept/reject/delete). Reads with suggestionsViewMode=SUGGESTIONS_INLINE across body, tabs, headers, footers and footnotes.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop()
            },
            "required": ["documentId"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let result = fetch_doc_suggestions(&ctx.google().docs(), &doc_id, true).await?;
            let link = format!("https://docs.google.com/document/d/{doc_id}/edit");
            if result.suggestions.is_empty() {
                return Ok(format!(
                    "No pending suggestions found in document {doc_id}. Link: {link}"
                ));
            }
            let mut lines = Vec::new();
            if result.preview_degraded {
                lines.push("Note: suggestion-thread metadata unavailable. Showing inline markers only; author/dates unavailable.".to_string());
            }
            lines.push(format!("Pending suggestions in document {doc_id}:"));
            for (sid, info) in &result.suggestions {
                let types = if info.types.is_empty() {
                    "suggestion".to_string()
                } else {
                    info.types.join("+")
                };
                let tab = info
                    .tab_id
                    .as_deref()
                    .map(|t| format!(" (tab: {t})"))
                    .unwrap_or_default();
                let preview = info.text_preview.replace('\n', "\\n");
                let short = if preview.chars().count() > 80 {
                    format!("{}...", truncate_chars(&preview, 80))
                } else {
                    preview
                };
                let rendered = if short.is_empty() {
                    "(no text preview)".to_string()
                } else {
                    format!("\"{short}\"")
                };
                let mut meta = Vec::new();
                if let Some(ref a) = info.author {
                    meta.push(format!("author: {a}"));
                }
                if let Some(ref ct) = info.create_time {
                    meta.push(format!("created: {ct}"));
                }
                let meta_str = if meta.is_empty() {
                    String::new()
                } else {
                    format!(" | {}", meta.join(", "))
                };
                lines.push(format!("  {sid} | {types}{tab} | {rendered}{meta_str}"));
            }
            lines.push(format!("Link: {link}"));
            Ok(lines.join("\n"))
        },
    );
}

fn register_manage_suggestions(registry: &mut ToolRegistry) {
    registry.add(
        "manageSuggestions",
        "Accepts, rejects or deletes pending suggestion threads in a Google Doc (created in Suggesting mode or via suggestMode=true writes). Call listSuggestions first to get suggestion IDs.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "action": { "type": "string", "enum": ["accept", "reject", "delete"], "description": "'accept', 'reject', or 'delete'." },
                "suggestionIds": {
                    "type": "array",
                    "items": { "type": "string", "minLength": 1 },
                    "minItems": 1,
                    "description": "One or more suggestion thread IDs from listSuggestions."
                }
            },
            "required": ["documentId", "action", "suggestionIds"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let action = req_str(&args, "action")?;
            let key = match action {
                "accept" => "acceptSuggestion",
                "reject" => "rejectSuggestion",
                "delete" => "deleteSuggestion",
                _ => return Err(ToolError::user("action must be one of 'accept', 'reject', 'delete'")),
            };
            let ids: Vec<String> = args
                .get("suggestionIds")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|v| v.as_str().map(ToString::to_string)).collect())
                .unwrap_or_default();
            if ids.is_empty() {
                return Err(ToolError::user("suggestionIds must contain at least one ID."));
            }

            let requests: Vec<Value> = ids
                .iter()
                .map(|sid| json!({ key: { "suggestionId": sid } }))
                .collect();
            let res = execute_batch_update(&ctx.google().docs(), &doc_id, &requests, BatchUpdateOptions::default()).await?;
            let state = res.get("commentUpdateState").and_then(|v| v.as_str());
            let link = format!("https://docs.google.com/document/d/{doc_id}/edit");
            if state == Some("ALL_SAVED") {
                return Ok(format!(
                    "Successfully applied '{action}' to {} suggestion(s) in document {doc_id}. Link: {link}",
                    ids.len()
                ));
            }
            Ok(format!(
                "Requested '{action}' on {} suggestion(s), but the API did not confirm the change was saved (comment_update_state: {}). Re-check with listSuggestions before assuming it applied. Link: {link}",
                ids.len(),
                state.unwrap_or("MISSING")
            ))
        },
    );
}
