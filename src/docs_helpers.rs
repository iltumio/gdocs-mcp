use std::path::Path;
use std::time::Instant;

use serde_json::{Value, json};

use crate::error::{ToolError, ToolResult};
use crate::google::docs::{DocsApi, DocumentGetOptions};
use crate::google::drive::DriveApi;
use crate::google::script::ScriptApi;
use crate::types::{ParagraphStyleArgs, RgbColor, TextStyleArgs, hex_to_rgb_color};

pub const MAX_BATCH_UPDATE_REQUESTS: usize = 50;

/// Google Docs indices are counted in UTF-16 code units (matching JavaScript `string.length`).
#[inline]
pub fn utf16_len(s: &str) -> i64 {
    s.encode_utf16().count() as i64
}

// ---------------------------------------------------------------------------
// Tab field masks (ported from src/tools/docs/tabFieldMasks.ts)
// ---------------------------------------------------------------------------

pub const TAB_ID_PROPERTIES: &str = "tabProperties(tabId)";
pub const TAB_LIST_PROPERTIES: &str = "tabProperties(tabId,title,index,parentTabId)";

pub fn build_tabs_field_mask(document_tab_fields: &str) -> String {
    let child3 = format!("childTabs({TAB_ID_PROPERTIES},{document_tab_fields})");
    let child2 = format!("childTabs({TAB_ID_PROPERTIES},{document_tab_fields},{child3})");
    let child1 = format!("childTabs({TAB_ID_PROPERTIES},{document_tab_fields},{child2})");
    format!("tabs({TAB_ID_PROPERTIES},{document_tab_fields},{child1})")
}

pub fn tab_body_range_fields() -> String {
    build_tabs_field_mask("documentTab(body(content(startIndex,endIndex)))")
}

pub fn tab_body_end_index_fields() -> String {
    build_tabs_field_mask("documentTab(body(content(endIndex)))")
}

pub fn tab_list_fields() -> String {
    let child = format!(
        "childTabs({TAB_LIST_PROPERTIES},childTabs({TAB_LIST_PROPERTIES},childTabs({TAB_LIST_PROPERTIES})))"
    );
    format!("title,tabs({TAB_LIST_PROPERTIES},{child})")
}

pub fn tab_list_with_content_fields() -> String {
    let child = format!(
        "childTabs({TAB_LIST_PROPERTIES},childTabs({TAB_LIST_PROPERTIES},childTabs({TAB_LIST_PROPERTIES})))"
    );
    format!("title,tabs({TAB_LIST_PROPERTIES},{child},documentTab(body(content(endIndex))))")
}

pub const TABLE_INDEX_BODY_FIELDS: &str =
    "body(content(startIndex,endIndex,table(tableRows(tableCells(startIndex,endIndex)))))";

pub const TABLE_CONTENT_BASIC_BODY_FIELDS: &str = "body(content(startIndex,endIndex,table(tableRows(tableCells(startIndex,endIndex,content(paragraph(elements(textRun(content)))))))))";

pub const TABLE_CONTENT_INDEXED_BODY_FIELDS: &str = "body(content(startIndex,endIndex,table(tableRows(tableCells(startIndex,endIndex,content(startIndex,endIndex,paragraph(elements(startIndex,endIndex,textRun(content)))))))))";

pub const HEADING_BODY_FIELDS: &str = "body(content(startIndex,endIndex,paragraph(paragraphStyle(namedStyleType),elements(textRun(content))),table(tableRows(tableCells(startIndex,endIndex,content(paragraph(elements(textRun(content)))))))))";

pub const SMART_CHIP_BODY_FIELDS: &str = "body(content(paragraph(elements(startIndex,endIndex,dateElement(dateId,dateElementProperties),richLink(richLinkId,richLinkProperties),person(personId,personProperties))),table(tableRows(tableCells(content(paragraph(elements(startIndex,endIndex,dateElement(dateId,dateElementProperties),richLink(richLinkId,richLinkProperties),person(personId,personProperties)))))))))";

pub fn build_document_get_fields(body_fields: &str, tab_id: Option<&str>) -> String {
    match tab_id {
        Some(_) => build_tabs_field_mask(&format!("documentTab({body_fields})")),
        None => body_fields.to_string(),
    }
}

// ---------------------------------------------------------------------------
// Core Batch Update
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Clone)]
pub struct BatchUpdateOptions {
    pub suggest_mode: bool,
}

pub async fn execute_batch_update(
    docs: &DocsApi,
    document_id: &str,
    requests: &[Value],
    opts: BatchUpdateOptions,
) -> ToolResult<Value> {
    if requests.is_empty() {
        return Ok(json!({}));
    }

    if requests.len() > MAX_BATCH_UPDATE_REQUESTS {
        tracing::warn!(
            "Attempting batch update with {} requests, exceeding typical limits.",
            requests.len()
        );
    }

    let write_control = opts.suggest_mode.then(|| json!({ "writeMode": "SUGGEST" }));

    match docs
        .batch_update(document_id, requests, write_control)
        .await
    {
        Ok(data) => Ok(data),
        Err(err) => {
            tracing::error!(
                "Google API batchUpdate Error for doc {document_id}: {}",
                err.message
            );
            if err.status == Some(400) && err.message.contains("Invalid requests") {
                return Err(ToolError::user(format!(
                    "Invalid request sent to Google Docs API. Details: {}",
                    err.message
                )));
            }
            if err.status == Some(404) {
                return Err(ToolError::user(format!(
                    "Document not found (ID: {document_id}). Check the ID."
                )));
            }
            if err.status == Some(403) {
                return Err(ToolError::user(format!(
                    "Permission denied for document (ID: {document_id}). Ensure the authenticated user has edit access."
                )));
            }
            Err(ToolError::internal(format!(
                "Google API Error ({:?}): {}",
                err.status, err.message
            )))
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct PhaseStats {
    pub requests: usize,
    pub api_calls: usize,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, Default)]
pub struct BatchUpdatePhases {
    pub delete: PhaseStats,
    pub insert: PhaseStats,
    pub format: PhaseStats,
}

#[derive(Debug, Clone, Default)]
pub struct BatchUpdateMetadata {
    pub total_requests: usize,
    pub phases: BatchUpdatePhases,
    pub total_api_calls: usize,
    pub total_elapsed_ms: u64,
    pub comment_update_state: Option<String>,
    pub suggestion_responses: Vec<Value>,
}

fn is_insert_request(r: &Value) -> bool {
    let Some(obj) = r.as_object() else {
        return false;
    };
    obj.contains_key("insertText")
        || obj.contains_key("insertTable")
        || obj.contains_key("insertPageBreak")
        || obj.contains_key("insertInlineImage")
        || obj.contains_key("insertSectionBreak")
}

pub async fn execute_batch_update_with_splitting(
    docs: &DocsApi,
    document_id: &str,
    requests: &[Value],
    opts: BatchUpdateOptions,
) -> ToolResult<BatchUpdateMetadata> {
    let overall_start = Instant::now();
    if requests.is_empty() {
        return Ok(BatchUpdateMetadata::default());
    }

    let delete_reqs: Vec<Value> = requests
        .iter()
        .filter(|r| r.get("deleteContentRange").is_some())
        .cloned()
        .collect();
    let insert_reqs: Vec<Value> = requests
        .iter()
        .filter(|r| r.get("deleteContentRange").is_none() && is_insert_request(r))
        .cloned()
        .collect();
    let format_reqs: Vec<Value> = requests
        .iter()
        .filter(|r| r.get("deleteContentRange").is_none() && !is_insert_request(r))
        .cloned()
        .collect();

    let mut total_api_calls = 0usize;
    let mut suggestion_responses = Vec::new();
    let mut batch_states: Vec<Option<String>> = Vec::new();

    let mut run_phase = async |phase_reqs: &[Value]| -> ToolResult<PhaseStats> {
        let start = Instant::now();
        let mut calls = 0usize;
        for chunk in phase_reqs.chunks(MAX_BATCH_UPDATE_REQUESTS) {
            let res = execute_batch_update(docs, document_id, chunk, opts.clone()).await?;
            if let Some(arr) = res.get("suggestionResponses").and_then(|v| v.as_array()) {
                suggestion_responses.extend(arr.iter().cloned());
            }
            if opts.suggest_mode {
                batch_states.push(
                    res.get("commentUpdateState")
                        .and_then(|v| v.as_str())
                        .map(ToString::to_string),
                );
            }
            calls += 1;
            total_api_calls += 1;
        }
        Ok(PhaseStats {
            requests: phase_reqs.len(),
            api_calls: calls,
            elapsed_ms: start.elapsed().as_millis() as u64,
        })
    };

    let delete_stats = run_phase(&delete_reqs).await?;
    let insert_stats = run_phase(&insert_reqs).await?;
    let format_stats = run_phase(&format_reqs).await?;

    let comment_update_state = if opts.suggest_mode {
        if !batch_states.is_empty()
            && batch_states
                .iter()
                .all(|s| s.as_deref() == Some("ALL_SAVED"))
        {
            Some("ALL_SAVED".to_string())
        } else {
            Some(
                batch_states
                    .iter()
                    .find(|s| s.as_deref() != Some("ALL_SAVED"))
                    .and_then(|s| s.clone())
                    .unwrap_or_else(|| "MISSING".to_string()),
            )
        }
    } else {
        None
    };

    Ok(BatchUpdateMetadata {
        total_requests: requests.len(),
        phases: BatchUpdatePhases {
            delete: delete_stats,
            insert: insert_stats,
            format: format_stats,
        },
        total_api_calls,
        total_elapsed_ms: overall_start.elapsed().as_millis() as u64,
        comment_update_state,
        suggestion_responses,
    })
}

// ---------------------------------------------------------------------------
// Text Finding Helper
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexRange {
    pub start_index: i64,
    pub end_index: i64,
}

pub async fn find_text_range(
    docs: &DocsApi,
    document_id: &str,
    text_to_find: &str,
    instance: usize,
    tab_id: Option<&str>,
) -> ToolResult<Option<IndexRange>> {
    let needs_tabs = tab_id.is_some();
    let fields = if needs_tabs {
        build_tabs_field_mask(
            "documentTab(body(content(paragraph(elements(startIndex,endIndex,textRun(content))),table,sectionBreak,tableOfContents,startIndex,endIndex)))",
        )
    } else {
        "body(content(paragraph(elements(startIndex,endIndex,textRun(content))),table,sectionBreak,tableOfContents,startIndex,endIndex))".to_string()
    };

    let doc = docs
        .get(
            document_id,
            DocumentGetOptions {
                include_tabs_content: needs_tabs.then_some(true),
                fields: Some(fields),
                ..Default::default()
            },
        )
        .await
        .map_err(|err| {
            if err.status == Some(404) {
                ToolError::user(format!(
                    "Document not found while searching text (ID: {document_id})."
                ))
            } else if err.status == Some(403) {
                ToolError::user(format!(
                    "Permission denied while searching text in doc {document_id}."
                ))
            } else {
                ToolError::internal(format!(
                    "Failed to retrieve doc for text searching: {}",
                    err.message
                ))
            }
        })?;

    let body_content = if let Some(tid) = tab_id {
        let target_tab = find_tab_by_id(&doc, tid).ok_or_else(|| {
            ToolError::user(format!("Tab with ID \"{tid}\" not found in document."))
        })?;
        target_tab
            .get("documentTab")
            .and_then(|dt| dt.get("body"))
            .and_then(|b| b.get("content"))
            .and_then(|c| c.as_array())
            .ok_or_else(|| {
                ToolError::user(format!(
                    "Tab \"{tid}\" does not have content (may not be a document tab)."
                ))
            })?
    } else {
        match doc
            .get("body")
            .and_then(|b| b.get("content"))
            .and_then(|c| c.as_array())
        {
            Some(c) => c,
            None => return Ok(None),
        }
    };

    struct Segment {
        text: String,
        utf16_len: i64,
        start: i64,
    }

    let mut segments: Vec<Segment> = Vec::new();
    fn collect(content: &[Value], segments: &mut Vec<Segment>) {
        for element in content {
            if let Some(pes) = element
                .get("paragraph")
                .and_then(|p| p.get("elements"))
                .and_then(|e| e.as_array())
            {
                for pe in pes {
                    if let (Some(text), Some(start), Some(_end)) = (
                        pe.get("textRun")
                            .and_then(|tr| tr.get("content"))
                            .and_then(|c| c.as_str()),
                        pe.get("startIndex").and_then(|v| v.as_i64()),
                        pe.get("endIndex").and_then(|v| v.as_i64()),
                    ) {
                        segments.push(Segment {
                            utf16_len: utf16_len(text),
                            text: text.to_string(),
                            start,
                        });
                    }
                }
            }
            if let Some(rows) = element
                .get("table")
                .and_then(|t| t.get("tableRows"))
                .and_then(|r| r.as_array())
            {
                for row in rows {
                    if let Some(cells) = row.get("tableCells").and_then(|c| c.as_array()) {
                        for cell in cells {
                            if let Some(cc) = cell.get("content").and_then(|c| c.as_array()) {
                                collect(cc, segments);
                            }
                        }
                    }
                }
            }
        }
    }

    collect(body_content, &mut segments);
    segments.sort_by_key(|s| s.start);

    // Build full text as UTF-16 code units + map back to doc indices
    let mut full_text = String::new();
    for seg in &segments {
        full_text.push_str(&seg.text);
    }

    let target_utf16_len = utf16_len(text_to_find);
    let mut found_count = 0usize;
    let mut byte_search_from = 0usize;

    while found_count < instance {
        let Some(rel_byte) = full_text[byte_search_from..].find(text_to_find) else {
            break;
        };
        let match_byte = byte_search_from + rel_byte;
        found_count += 1;

        if found_count == instance {
            let target_start_u16 = utf16_len(&full_text[..match_byte]);
            let target_end_u16 = target_start_u16 + target_utf16_len;

            let mut start_idx: Option<i64> = None;
            let mut end_idx: Option<i64> = None;
            let mut cur_u16 = 0i64;

            for seg in &segments {
                let seg_start = cur_u16;
                let seg_end = seg_start + seg.utf16_len;

                if start_idx.is_none()
                    && target_start_u16 >= seg_start
                    && target_start_u16 < seg_end
                {
                    start_idx = Some(seg.start + (target_start_u16 - seg_start));
                }
                if target_end_u16 > seg_start && target_end_u16 <= seg_end {
                    end_idx = Some(seg.start + (target_end_u16 - seg_start));
                    break;
                }
                cur_u16 = seg_end;
            }

            return match (start_idx, end_idx) {
                (Some(s), Some(e)) => Ok(Some(IndexRange {
                    start_index: s,
                    end_index: e,
                })),
                _ => Ok(None),
            };
        }

        // Advance by one char for next match search
        let next_char_len = full_text[match_byte..]
            .chars()
            .next()
            .map(|c| c.len_utf8())
            .unwrap_or(1);
        byte_search_from = match_byte + next_char_len;
    }

    Ok(None)
}

// ---------------------------------------------------------------------------
// Element Finder
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FoundElement {
    #[serde(rename = "type")]
    pub kind: String,
    pub start_index: i64,
    pub end_index: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

pub async fn find_elements(
    docs: &DocsApi,
    document_id: &str,
    text_query: Option<&str>,
    element_type: Option<&str>,
) -> ToolResult<Vec<FoundElement>> {
    if text_query.is_none() && element_type.is_none() {
        return Err(ToolError::user(
            "findElement requires at least one of \"textQuery\" or \"elementType\".",
        ));
    }

    let doc = docs
        .get(
            document_id,
            DocumentGetOptions {
                fields: Some(
                    "body(content(startIndex,endIndex,table(rows,columns,tableRows(tableCells(content(paragraph(elements(startIndex,endIndex,textRun(content))))))),paragraph(elements(startIndex,endIndex,textRun(content)))))".to_string(),
                ),
                ..Default::default()
            },
        )
        .await
        .map_err(|err| {
            if err.status == Some(404) {
                ToolError::user(format!("Document not found (ID: {document_id})."))
            } else if err.status == Some(403) {
                ToolError::user(format!("Permission denied for document {document_id}."))
            } else {
                ToolError::internal(format!(
                    "Failed to retrieve document for findElement: {}",
                    err.message
                ))
            }
        })?;

    let Some(content) = doc
        .get("body")
        .and_then(|b| b.get("content"))
        .and_then(|c| c.as_array())
    else {
        return Ok(Vec::new());
    };

    let mut results = Vec::new();

    match element_type {
        Some("paragraph") | Some("table") => {
            let want = element_type.unwrap();
            for el in content {
                let (Some(start), Some(end)) = (
                    el.get("startIndex").and_then(|v| v.as_i64()),
                    el.get("endIndex").and_then(|v| v.as_i64()),
                ) else {
                    continue;
                };
                if want == "paragraph"
                    && let Some(pes) = el
                        .get("paragraph")
                        .and_then(|p| p.get("elements"))
                        .and_then(|e| e.as_array())
                {
                    let mut text = String::new();
                    for pe in pes {
                        if let Some(c) = pe
                            .get("textRun")
                            .and_then(|tr| tr.get("content"))
                            .and_then(|v| v.as_str())
                        {
                            text.push_str(c);
                        }
                    }
                    let trimmed = text.strip_suffix('\n').unwrap_or(&text);
                    let preview: String = trimmed.chars().take(120).collect();
                    results.push(FoundElement {
                        kind: "paragraph".to_string(),
                        start_index: start,
                        end_index: end,
                        instance: None,
                        text: Some(preview),
                    });
                } else if want == "table"
                    && let Some(tbl) = el.get("table")
                {
                    let rows = tbl
                        .get("rows")
                        .and_then(|v| v.as_i64())
                        .map(|n| n.to_string())
                        .unwrap_or_else(|| "?".to_string());
                    let cols = tbl
                        .get("columns")
                        .and_then(|v| v.as_i64())
                        .map(|n| n.to_string())
                        .unwrap_or_else(|| "?".to_string());
                    results.push(FoundElement {
                        kind: "table".to_string(),
                        start_index: start,
                        end_index: end,
                        instance: None,
                        text: Some(format!("table {rows}x{cols}")),
                    });
                }
            }
            if text_query.is_none() {
                return Ok(results);
            }
        }
        Some("list") | Some("image") => {
            return Err(ToolError::user(format!(
                "elementType \"{}\" is not supported. Omit elementType and pass textQuery to locate content by text.",
                element_type.unwrap()
            )));
        }
        _ => {}
    }

    if let Some(query) = text_query {
        struct ParaUnit {
            text: String,
            /// Maps each UTF-16 code unit position in `text` to its document index
            u16_map: Vec<i64>,
            first_index: i64,
        }

        let mut units: Vec<ParaUnit> = Vec::new();

        fn collect_units(items: &[Value], units: &mut Vec<ParaUnit>) {
            for element in items {
                if let Some(pes) = element
                    .get("paragraph")
                    .and_then(|p| p.get("elements"))
                    .and_then(|e| e.as_array())
                {
                    let mut text = String::new();
                    let mut u16_map: Vec<i64> = Vec::new();
                    let flush =
                        |text: &mut String, u16_map: &mut Vec<i64>, units: &mut Vec<ParaUnit>| {
                            if !u16_map.is_empty() {
                                let first = u16_map[0];
                                units.push(ParaUnit {
                                    text: std::mem::take(text),
                                    u16_map: std::mem::take(u16_map),
                                    first_index: first,
                                });
                            }
                        };
                    for pe in pes {
                        let content = pe
                            .get("textRun")
                            .and_then(|tr| tr.get("content"))
                            .and_then(|v| v.as_str());
                        let start = pe.get("startIndex").and_then(|v| v.as_i64());
                        if let (Some(c), Some(s)) = (content, start) {
                            if !u16_map.is_empty() && s != *u16_map.last().unwrap() + 1 {
                                flush(&mut text, &mut u16_map, units);
                            }
                            let len_u16 = utf16_len(c);
                            text.push_str(c);
                            for offset in 0..len_u16 {
                                u16_map.push(s + offset);
                            }
                        } else {
                            flush(&mut text, &mut u16_map, units);
                        }
                    }
                    flush(&mut text, &mut u16_map, units);
                }

                if let Some(rows) = element
                    .get("table")
                    .and_then(|t| t.get("tableRows"))
                    .and_then(|r| r.as_array())
                {
                    for row in rows {
                        if let Some(cells) = row.get("tableCells").and_then(|c| c.as_array()) {
                            for cell in cells {
                                if let Some(cc) = cell.get("content").and_then(|c| c.as_array()) {
                                    collect_units(cc, units);
                                }
                            }
                        }
                    }
                }
            }
        }

        collect_units(content, &mut units);
        units.sort_by_key(|u| u.first_index);

        let query_u16_len = utf16_len(query) as usize;
        let mut instance = 0usize;
        for unit in &units {
            let mut from_byte = 0usize;
            while let Some(rel) = unit.text[from_byte..].find(query) {
                let abs_byte = from_byte + rel;
                let u16_pos = utf16_len(&unit.text[..abs_byte]) as usize;
                instance += 1;
                if u16_pos + query_u16_len <= unit.u16_map.len() && query_u16_len > 0 {
                    results.push(FoundElement {
                        kind: "text".to_string(),
                        start_index: unit.u16_map[u16_pos],
                        end_index: unit.u16_map[u16_pos + query_u16_len - 1] + 1,
                        instance: Some(instance),
                        text: Some(query.to_string()),
                    });
                }
                from_byte = abs_byte + query.len().max(1);
            }
        }
    }

    Ok(results)
}

// ---------------------------------------------------------------------------
// Paragraph Boundary Helper
// ---------------------------------------------------------------------------

pub async fn get_paragraph_range(
    docs: &DocsApi,
    document_id: &str,
    index_within: i64,
    tab_id: Option<&str>,
) -> ToolResult<Option<IndexRange>> {
    let needs_tabs = tab_id.is_some();
    let fields = if needs_tabs {
        build_tabs_field_mask(
            "documentTab(body(content(startIndex,endIndex,paragraph,table,sectionBreak,tableOfContents)))",
        )
    } else {
        "body(content(startIndex,endIndex,paragraph,table,sectionBreak,tableOfContents))"
            .to_string()
    };

    let doc = docs
        .get(
            document_id,
            DocumentGetOptions {
                include_tabs_content: needs_tabs.then_some(true),
                fields: Some(fields),
                ..Default::default()
            },
        )
        .await
        .map_err(|err| {
            if err.status == Some(404) {
                ToolError::user(format!(
                    "Document not found while finding paragraph (ID: {document_id})."
                ))
            } else if err.status == Some(403) {
                ToolError::user(format!(
                    "Permission denied while accessing doc {document_id}."
                ))
            } else {
                ToolError::internal(format!("Failed to find paragraph: {}", err.message))
            }
        })?;

    let body_content = if let Some(tid) = tab_id {
        let target_tab = find_tab_by_id(&doc, tid).ok_or_else(|| {
            ToolError::user(format!("Tab with ID \"{tid}\" not found in document."))
        })?;
        target_tab
            .get("documentTab")
            .and_then(|dt| dt.get("body"))
            .and_then(|b| b.get("content"))
            .and_then(|c| c.as_array())
            .ok_or_else(|| {
                ToolError::user(format!(
                    "Tab \"{tid}\" does not have content (may not be a document tab)."
                ))
            })?
    } else {
        match doc
            .get("body")
            .and_then(|b| b.get("content"))
            .and_then(|c| c.as_array())
        {
            Some(c) => c,
            None => return Ok(None),
        }
    };

    fn find_para(content: &[Value], index_within: i64) -> Option<IndexRange> {
        for element in content {
            let (Some(start), Some(end)) = (
                element.get("startIndex").and_then(|v| v.as_i64()),
                element.get("endIndex").and_then(|v| v.as_i64()),
            ) else {
                continue;
            };
            if index_within >= start && index_within < end {
                if element.get("paragraph").is_some() {
                    return Some(IndexRange {
                        start_index: start,
                        end_index: end,
                    });
                }
                if let Some(rows) = element
                    .get("table")
                    .and_then(|t| t.get("tableRows"))
                    .and_then(|r| r.as_array())
                {
                    for row in rows {
                        if let Some(cells) = row.get("tableCells").and_then(|c| c.as_array()) {
                            for cell in cells {
                                if let Some(cc) = cell.get("content").and_then(|c| c.as_array())
                                    && let Some(found) = find_para(cc, index_within)
                                {
                                    return Some(found);
                                }
                            }
                        }
                    }
                }
            }
        }
        None
    }

    Ok(find_para(body_content, index_within))
}

// ---------------------------------------------------------------------------
// Style Request Builders
// ---------------------------------------------------------------------------

pub struct BuiltStyleRequest {
    pub request: Value,
    pub fields: Vec<String>,
}

pub fn build_update_text_style_request(
    start_index: i64,
    end_index: i64,
    style: &TextStyleArgs,
    tab_id: Option<&str>,
) -> ToolResult<Option<BuiltStyleRequest>> {
    let mut text_style = serde_json::Map::new();
    let mut fields: Vec<String> = Vec::new();

    if let Some(b) = style.bold {
        text_style.insert("bold".into(), json!(b));
        fields.push("bold".into());
    }
    if let Some(i) = style.italic {
        text_style.insert("italic".into(), json!(i));
        fields.push("italic".into());
    }
    if let Some(u) = style.underline {
        text_style.insert("underline".into(), json!(u));
        fields.push("underline".into());
    }
    if let Some(s) = style.strikethrough {
        text_style.insert("strikethrough".into(), json!(s));
        fields.push("strikethrough".into());
    }
    if let Some(fs) = style.font_size {
        text_style.insert("fontSize".into(), json!({ "magnitude": fs, "unit": "PT" }));
        fields.push("fontSize".into());
    }
    if let Some(ref ff) = style.font_family {
        text_style.insert("weightedFontFamily".into(), json!({ "fontFamily": ff }));
        fields.push("weightedFontFamily".into());
    }
    if let Some(ref fg) = style.foreground_color {
        let rgb = hex_to_rgb_color(fg)
            .ok_or_else(|| ToolError::user(format!("Invalid foreground hex color format: {fg}")))?;
        text_style.insert(
            "foregroundColor".into(),
            json!({ "color": { "rgbColor": rgb } }),
        );
        fields.push("foregroundColor".into());
    }
    if let Some(ref bg) = style.background_color {
        let rgb = hex_to_rgb_color(bg)
            .ok_or_else(|| ToolError::user(format!("Invalid background hex color format: {bg}")))?;
        text_style.insert(
            "backgroundColor".into(),
            json!({ "color": { "rgbColor": rgb } }),
        );
        fields.push("backgroundColor".into());
    }
    if let Some(ref link) = style.link_url {
        text_style.insert("link".into(), json!({ "url": link }));
        fields.push("link".into());
    }

    if fields.is_empty() {
        return Ok(None);
    }

    let mut range = json!({ "startIndex": start_index, "endIndex": end_index });
    if let Some(tid) = tab_id {
        range["tabId"] = json!(tid);
    }

    let request = json!({
        "updateTextStyle": {
            "range": range,
            "textStyle": Value::Object(text_style),
            "fields": fields.join(",")
        }
    });
    Ok(Some(BuiltStyleRequest { request, fields }))
}

pub fn build_update_paragraph_style_request(
    start_index: i64,
    end_index: i64,
    style: &ParagraphStyleArgs,
    tab_id: Option<&str>,
) -> Option<BuiltStyleRequest> {
    let mut para_style = serde_json::Map::new();
    let mut fields: Vec<String> = Vec::new();

    if let Some(ref align) = style.alignment {
        para_style.insert("alignment".into(), json!(align));
        fields.push("alignment".into());
    }
    if let Some(v) = style.indent_start {
        para_style.insert(
            "indentStart".into(),
            json!({ "magnitude": v, "unit": "PT" }),
        );
        fields.push("indentStart".into());
    }
    if let Some(v) = style.indent_end {
        para_style.insert("indentEnd".into(), json!({ "magnitude": v, "unit": "PT" }));
        fields.push("indentEnd".into());
    }
    if let Some(v) = style.space_above {
        para_style.insert("spaceAbove".into(), json!({ "magnitude": v, "unit": "PT" }));
        fields.push("spaceAbove".into());
    }
    if let Some(v) = style.space_below {
        para_style.insert("spaceBelow".into(), json!({ "magnitude": v, "unit": "PT" }));
        fields.push("spaceBelow".into());
    }
    if let Some(ref ns) = style.named_style_type {
        para_style.insert("namedStyleType".into(), json!(ns));
        fields.push("namedStyleType".into());
    }
    if let Some(v) = style.keep_with_next {
        para_style.insert("keepWithNext".into(), json!(v));
        fields.push("keepWithNext".into());
    }

    if fields.is_empty() {
        return None;
    }

    let mut range = json!({ "startIndex": start_index, "endIndex": end_index });
    if let Some(tid) = tab_id {
        range["tabId"] = json!(tid);
    }

    let request = json!({
        "updateParagraphStyle": {
            "range": range,
            "paragraphStyle": Value::Object(para_style),
            "fields": fields.join(",")
        }
    });
    Some(BuiltStyleRequest { request, fields })
}

// ---------------------------------------------------------------------------
// Table Style & Structure Request Builders
// ---------------------------------------------------------------------------

pub fn build_table_start_location(table_start_index: i64, tab_id: Option<&str>) -> Value {
    let mut loc = json!({ "index": table_start_index });
    if let Some(tid) = tab_id {
        loc["tabId"] = json!(tid);
    }
    loc
}

pub fn build_insert_table_row_request(
    table_start_index: i64,
    row_index: i64,
    insert_below: bool,
    tab_id: Option<&str>,
) -> Value {
    json!({
        "insertTableRow": {
            "tableCellLocation": {
                "tableStartLocation": build_table_start_location(table_start_index, tab_id),
                "rowIndex": row_index,
                "columnIndex": 0
            },
            "insertBelow": insert_below
        }
    })
}

pub fn build_delete_table_row_request(
    table_start_index: i64,
    row_index: i64,
    tab_id: Option<&str>,
) -> Value {
    json!({
        "deleteTableRow": {
            "tableCellLocation": {
                "tableStartLocation": build_table_start_location(table_start_index, tab_id),
                "rowIndex": row_index,
                "columnIndex": 0
            }
        }
    })
}

#[derive(Debug, Default, Clone)]
pub struct TableCellStyleArgs {
    pub background_color: Option<RgbColor>,
    pub content_alignment: Option<String>,
    pub row_span: Option<i64>,
    pub column_span: Option<i64>,
    pub padding_top_pt: Option<f64>,
    pub padding_bottom_pt: Option<f64>,
    pub padding_left_pt: Option<f64>,
    pub padding_right_pt: Option<f64>,
    pub border_top: Option<Value>,
    pub border_bottom: Option<Value>,
    pub border_left: Option<Value>,
    pub border_right: Option<Value>,
}

fn pt_dim(magnitude: f64) -> Value {
    json!({ "magnitude": magnitude, "unit": "PT" })
}

pub fn build_table_border(color: &RgbColor, width_pt: f64, dash_style: &str) -> Value {
    json!({
        "color": { "color": { "rgbColor": color } },
        "width": pt_dim(width_pt),
        "dashStyle": dash_style
    })
}

pub fn build_table_cell_style_request(
    table_start_index: i64,
    row_index: i64,
    column_index: i64,
    style: &TableCellStyleArgs,
    tab_id: Option<&str>,
) -> Option<BuiltStyleRequest> {
    let mut tcs = serde_json::Map::new();
    let mut fields = Vec::new();

    if let Some(ref bg) = style.background_color {
        tcs.insert(
            "backgroundColor".into(),
            json!({ "color": { "rgbColor": bg } }),
        );
        fields.push("backgroundColor".into());
    }
    if let Some(ref ca) = style.content_alignment {
        tcs.insert("contentAlignment".into(), json!(ca));
        fields.push("contentAlignment".into());
    }
    if let Some(v) = style.padding_top_pt {
        tcs.insert("paddingTop".into(), pt_dim(v));
        fields.push("paddingTop".into());
    }
    if let Some(v) = style.padding_bottom_pt {
        tcs.insert("paddingBottom".into(), pt_dim(v));
        fields.push("paddingBottom".into());
    }
    if let Some(v) = style.padding_left_pt {
        tcs.insert("paddingLeft".into(), pt_dim(v));
        fields.push("paddingLeft".into());
    }
    if let Some(v) = style.padding_right_pt {
        tcs.insert("paddingRight".into(), pt_dim(v));
        fields.push("paddingRight".into());
    }
    if let Some(ref b) = style.border_top {
        tcs.insert("borderTop".into(), b.clone());
        fields.push("borderTop".into());
    }
    if let Some(ref b) = style.border_bottom {
        tcs.insert("borderBottom".into(), b.clone());
        fields.push("borderBottom".into());
    }
    if let Some(ref b) = style.border_left {
        tcs.insert("borderLeft".into(), b.clone());
        fields.push("borderLeft".into());
    }
    if let Some(ref b) = style.border_right {
        tcs.insert("borderRight".into(), b.clone());
        fields.push("borderRight".into());
    }

    if fields.is_empty() {
        return None;
    }

    let request = json!({
        "updateTableCellStyle": {
            "tableRange": {
                "tableCellLocation": {
                    "tableStartLocation": build_table_start_location(table_start_index, tab_id),
                    "rowIndex": row_index,
                    "columnIndex": column_index
                },
                "rowSpan": style.row_span.unwrap_or(1),
                "columnSpan": style.column_span.unwrap_or(1)
            },
            "tableCellStyle": Value::Object(tcs),
            "fields": fields.join(",")
        }
    });
    Some(BuiltStyleRequest { request, fields })
}

pub fn build_table_column_width_request(
    table_start_index: i64,
    column_indices: &[i64],
    width_pt: f64,
    tab_id: Option<&str>,
) -> Value {
    json!({
        "updateTableColumnProperties": {
            "tableStartLocation": build_table_start_location(table_start_index, tab_id),
            "columnIndices": column_indices,
            "tableColumnProperties": {
                "widthType": "FIXED_WIDTH",
                "width": pt_dim(width_pt)
            },
            "fields": "widthType,width"
        }
    })
}

pub fn build_table_row_style_request(
    table_start_index: i64,
    row_indices: &[i64],
    min_row_height_pt: Option<f64>,
    prevent_overflow: Option<bool>,
    tab_id: Option<&str>,
) -> Option<Value> {
    let mut trs = serde_json::Map::new();
    let mut fields = Vec::new();
    if let Some(h) = min_row_height_pt {
        trs.insert("minRowHeight".into(), pt_dim(h));
        fields.push("minRowHeight");
    }
    if let Some(po) = prevent_overflow {
        trs.insert("preventOverflow".into(), json!(po));
        fields.push("preventOverflow");
    }
    if fields.is_empty() {
        return None;
    }
    Some(json!({
        "updateTableRowStyle": {
            "tableStartLocation": build_table_start_location(table_start_index, tab_id),
            "rowIndices": row_indices,
            "tableRowStyle": Value::Object(trs),
            "fields": fields.join(",")
        }
    }))
}

pub fn build_pin_table_header_rows_request(
    table_start_index: i64,
    pinned_header_rows_count: i64,
    tab_id: Option<&str>,
) -> Value {
    json!({
        "pinTableHeaderRows": {
            "tableStartLocation": build_table_start_location(table_start_index, tab_id),
            "pinnedHeaderRowsCount": pinned_header_rows_count
        }
    })
}

// ---------------------------------------------------------------------------
// Feature Helpers: Table, InsertText, Images, Tabs
// ---------------------------------------------------------------------------

pub async fn create_table(
    docs: &DocsApi,
    document_id: &str,
    rows: i64,
    columns: i64,
    index: i64,
    tab_id: Option<&str>,
) -> ToolResult<Value> {
    if rows < 1 || columns < 1 {
        return Err(ToolError::user(
            "Table must have at least 1 row and 1 column.",
        ));
    }
    let mut loc = json!({ "index": index });
    if let Some(tid) = tab_id {
        loc["tabId"] = json!(tid);
    }
    let req = json!({
        "insertTable": {
            "location": loc,
            "rows": rows,
            "columns": columns
        }
    });
    execute_batch_update(docs, document_id, &[req], BatchUpdateOptions::default()).await
}

pub async fn insert_inline_image(
    docs: &DocsApi,
    document_id: &str,
    image_url: &str,
    index: i64,
    width: Option<f64>,
    height: Option<f64>,
    tab_id: Option<&str>,
) -> ToolResult<Value> {
    url::Url::parse(image_url)
        .map_err(|_| ToolError::user(format!("Invalid image URL format: {image_url}")))?;

    let mut loc = json!({ "index": index });
    if let Some(tid) = tab_id {
        loc["tabId"] = json!(tid);
    }

    let mut body = json!({
        "location": loc,
        "uri": image_url
    });
    if let (Some(w), Some(h)) = (width, height) {
        body["objectSize"] = json!({
            "height": { "magnitude": h, "unit": "PT" },
            "width": { "magnitude": w, "unit": "PT" }
        });
    }

    execute_batch_update(
        docs,
        document_id,
        &[json!({ "insertInlineImage": body })],
        BatchUpdateOptions::default(),
    )
    .await
}

/// Google Docs refuses larger images.
const MAX_IMAGE_BYTES: u64 = 50 * 1024 * 1024;

pub struct LocalImage {
    pub name: String,
    pub mime_type: &'static str,
    pub bytes: Vec<u8>,
}

/// Image type from the file's content. The extension proves nothing: any secret
/// can be called `.png`.
fn sniff_image_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some("image/webp")
    } else if bytes.starts_with(b"BM") && bytes.get(6..10) == Some(&[0; 4]) {
        Some("image/bmp")
    } else {
        None
    }
}

/// Reads a local image, refusing anything outside the working directory or that
/// is not an image. The path may come from a prompt injection, and the file is
/// about to leave this machine.
pub async fn load_local_image(local_file_path: &str) -> ToolResult<LocalImage> {
    let path = Path::new(local_file_path);
    if !path.exists() {
        return Err(ToolError::user(format!(
            "Image file not found: {local_file_path}"
        )));
    }

    let resolved = std::fs::canonicalize(path)
        .map_err(|e| ToolError::user(format!("Failed to resolve image path: {e}")))?;
    let cwd = std::env::current_dir()
        .and_then(std::fs::canonicalize)
        .map_err(|e| ToolError::internal(format!("Failed to resolve working directory: {e}")))?;
    if !resolved.starts_with(&cwd) {
        return Err(ToolError::user(
            "Image file path must be within the working directory.",
        ));
    }

    let info = std::fs::metadata(&resolved)
        .map_err(|e| ToolError::user(format!("Failed to read image file: {e}")))?;
    if !info.is_file() {
        return Err(ToolError::user(format!(
            "Not a regular file: {local_file_path}"
        )));
    }
    if info.len() > MAX_IMAGE_BYTES {
        return Err(ToolError::user("Image file is larger than 50 MB."));
    }

    let bytes = tokio::fs::read(&resolved)
        .await
        .map_err(|e| ToolError::user(format!("Failed to read image file: {e}")))?;
    let mime_type = sniff_image_type(&bytes).ok_or_else(|| {
        ToolError::user(format!(
            "Not a supported image: {local_file_path}. Its content must be PNG, JPEG, GIF, WebP or BMP."
        ))
    })?;

    Ok(LocalImage {
        name: path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("image")
            .to_string(),
        mime_type,
        bytes,
    })
}

/// Uploads an image to Drive, private to the user, and returns its file ID.
pub async fn upload_image_to_drive(
    drive: &DriveApi,
    image: &LocalImage,
    parent_folder_id: Option<&str>,
) -> ToolResult<String> {
    let mut metadata = json!({
        "name": image.name,
        "mimeType": image.mime_type
    });
    if let Some(pid) = parent_folder_id {
        metadata["parents"] = json!([pid]);
    }

    let upload_resp = drive
        .files_create_multipart(
            &[
                ("fields", "id,webViewLink,webContentLink".to_string()),
                ("supportsAllDrives", "true".to_string()),
            ],
            &metadata,
            image.mime_type,
            &image.bytes,
        )
        .await?;

    upload_resp
        .get("id")
        .and_then(|v| v.as_str())
        .map(ToString::to_string)
        .ok_or_else(|| ToolError::internal("Failed to upload image to Drive - no file ID returned"))
}

/// Inserts an image stored in Drive. The Docs API only takes public URLs, but it
/// copies the image into the document at once, so the file is made public just
/// for the insertion. Returns a warning if it could not be made private again.
pub async fn insert_drive_image(
    docs: &DocsApi,
    drive: &DriveApi,
    document_id: &str,
    file_id: &str,
    index: i64,
    size: (Option<f64>, Option<f64>),
    tab_id: Option<&str>,
) -> ToolResult<Option<String>> {
    let all_drives = ("supportsAllDrives", "true".to_string());
    let permission = drive
        .permissions_create(
            file_id,
            std::slice::from_ref(&all_drives),
            &json!({ "role": "reader", "type": "anyone" }),
        )
        .await?;
    let permission_id = permission
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("anyoneWithLink");

    let inserted = async {
        let info = drive
            .files_get(
                file_id,
                &[("fields", "webContentLink".to_string()), all_drives.clone()],
            )
            .await?;
        let url = info
            .get("webContentLink")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::internal("Failed to get public URL for uploaded image"))?;
        insert_inline_image(docs, document_id, url, index, size.0, size.1, tab_id).await
    }
    .await;

    // Also when the insertion failed: the file must not stay public.
    let warning = drive
        .permissions_delete(file_id, permission_id, &[all_drives])
        .await
        .err()
        .map(|e| {
            format!(
                "Warning: the uploaded image (Drive file {file_id}) is still readable by anyone with the link, because removing the public permission failed: {e}"
            )
        });

    match (inserted, warning) {
        (Ok(_), warning) => Ok(warning),
        (Err(e), None) => Err(e),
        (Err(e), Some(warning)) => Err(ToolError::user(format!("{e}. {warning}"))),
    }
}

pub async fn insert_image_via_apps_script(
    docs: &DocsApi,
    script: &ScriptApi,
    deployment_id: &str,
    document_id: &str,
    drive_file_id: &str,
    char_index: i64,
    tab_id: Option<&str>,
) -> ToolResult<()> {
    let marker = format!("[mcp-img-{drive_file_id}]");
    let mut loc = json!({ "index": char_index });
    if let Some(tid) = tab_id {
        loc["tabId"] = json!(tid);
    }

    execute_batch_update(
        docs,
        document_id,
        &[json!({ "insertText": { "location": loc, "text": marker } })],
        BatchUpdateOptions::default(),
    )
    .await?;

    let res = script
        .scripts_run(
            deployment_id,
            &json!({
                "function": "insertImageByFileId",
                "parameters": [document_id, drive_file_id]
            }),
        )
        .await?;

    let result = res.get("response").and_then(|r| r.get("result"));
    let ok = result
        .and_then(|r| r.get("success"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if !ok {
        let msg = result
            .and_then(|r| r.get("message"))
            .and_then(|v| v.as_str())
            .unwrap_or("Unknown Apps Script error");
        return Err(ToolError::internal(format!(
            "Apps Script image insertion failed: {msg}"
        )));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Tabs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct TabWithLevel {
    pub tab: Value,
    pub level: usize,
}

pub fn get_all_tabs(doc: &Value) -> Vec<TabWithLevel> {
    let mut all = Vec::new();
    let Some(tabs) = doc.get("tabs").and_then(|v| v.as_array()) else {
        return all;
    };
    fn walk(tab: &Value, all: &mut Vec<TabWithLevel>, level: usize) {
        all.push(TabWithLevel {
            tab: tab.clone(),
            level,
        });
        if let Some(children) = tab.get("childTabs").and_then(|v| v.as_array()) {
            for child in children {
                walk(child, all, level + 1);
            }
        }
    }
    for tab in tabs {
        walk(tab, &mut all, 0);
    }
    all
}

pub fn get_tab_text_length(document_tab: &Value) -> i64 {
    let Some(content) = document_tab
        .get("body")
        .and_then(|b| b.get("content"))
        .and_then(|c| c.as_array())
    else {
        return 0;
    };
    let mut total = 0i64;
    for el in content {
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
                    total += utf16_len(c);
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
                        if let Some(cc) = cell.get("content").and_then(|c| c.as_array()) {
                            for ce in cc {
                                if let Some(pes) = ce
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
                                            total += utf16_len(c);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    total
}

pub fn find_tab_by_id<'a>(doc: &'a Value, tab_id: &str) -> Option<&'a Value> {
    let tabs = doc.get("tabs")?.as_array()?;
    fn search<'a>(tabs: &'a [Value], tab_id: &str) -> Option<&'a Value> {
        for tab in tabs {
            if tab
                .get("tabProperties")
                .and_then(|p| p.get("tabId"))
                .and_then(|v| v.as_str())
                == Some(tab_id)
            {
                return Some(tab);
            }
            if let Some(children) = tab.get("childTabs").and_then(|v| v.as_array())
                && let Some(found) = search(children, tab_id)
            {
                return Some(found);
            }
        }
        None
    }
    search(tabs, tab_id)
}

pub async fn get_document_tab(
    docs: &DocsApi,
    document_id: &str,
    tab_id: &str,
    document_tab_fields: &str,
) -> ToolResult<Value> {
    let doc = docs
        .get(
            document_id,
            DocumentGetOptions {
                include_tabs_content: Some(true),
                suggestions_view_mode: Some("PREVIEW_WITHOUT_SUGGESTIONS".to_string()),
                fields: Some(build_tabs_field_mask(document_tab_fields)),
                ..Default::default()
            },
        )
        .await?;
    let tab = find_tab_by_id(&doc, tab_id).ok_or_else(|| {
        ToolError::user(format!("Tab with ID \"{tab_id}\" not found in document."))
    })?;
    if tab.get("documentTab").is_none() {
        return Err(ToolError::user(format!(
            "Tab \"{tab_id}\" does not have content (may not be a document tab)."
        )));
    }
    Ok(tab.clone())
}

pub async fn get_append_index(
    docs: &DocsApi,
    document_id: &str,
    tab_id: Option<&str>,
) -> ToolResult<i64> {
    let needs_tabs = tab_id.is_some();
    let doc = docs
        .get(
            document_id,
            DocumentGetOptions {
                include_tabs_content: needs_tabs.then_some(true),
                suggestions_view_mode: Some("PREVIEW_WITHOUT_SUGGESTIONS".to_string()),
                fields: Some(if needs_tabs {
                    build_tabs_field_mask("documentTab(body(content(endIndex)))")
                } else {
                    "body(content(endIndex))".to_string()
                }),
                ..Default::default()
            },
        )
        .await?;

    let content = if let Some(tid) = tab_id {
        let tab = find_tab_by_id(&doc, tid).ok_or_else(|| {
            ToolError::user(format!("Tab with ID \"{tid}\" not found in document."))
        })?;
        tab.get("documentTab")
            .ok_or_else(|| ToolError::user(format!("Tab \"{tid}\" does not have content.")))?
            .get("body")
            .and_then(|b| b.get("content"))
            .and_then(|c| c.as_array())
    } else {
        doc.get("body")
            .and_then(|b| b.get("content"))
            .and_then(|c| c.as_array())
    };

    let Some(content) = content else {
        return Ok(1);
    };
    let last_end = content
        .last()
        .and_then(|e| e.get("endIndex"))
        .and_then(|v| v.as_i64());
    Ok(last_end.map(|e| (e - 1).max(1)).unwrap_or(1))
}
