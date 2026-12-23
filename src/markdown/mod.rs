pub mod docs_to_markdown;
pub mod markdown_to_docs;

use std::collections::BTreeMap;
use std::time::Instant;

use serde_json::json;

use crate::docs_helpers::{
    BatchUpdateMetadata, BatchUpdateOptions, execute_batch_update_with_splitting, find_tab_by_id,
};
use crate::error::{ToolError, ToolResult};
use crate::google::docs::{DocsApi, DocumentGetOptions};

pub use docs_to_markdown::docs_json_to_markdown;
pub use markdown_to_docs::{ConversionOptions, convert_markdown_to_requests};

#[derive(Debug, Default, Clone)]
pub struct InsertMarkdownOptions {
    pub start_index: Option<i64>,
    pub tab_id: Option<String>,
    pub first_heading_as_title: bool,
    pub suggest_mode: bool,
}

#[derive(Debug, Clone)]
pub struct InsertMarkdownResult {
    pub total_requests: usize,
    pub requests_by_type: BTreeMap<String, usize>,
    pub parse_elapsed_ms: u64,
    pub batch_update: BatchUpdateMetadata,
    pub total_elapsed_ms: u64,
}

pub fn format_insert_result(result: &InsertMarkdownResult) -> String {
    let mut lines = Vec::new();
    lines.push(format!(
        "Markdown insert completed in {}ms",
        result.total_elapsed_ms
    ));
    lines.push(format!("  Parse: {}ms", result.parse_elapsed_ms));
    let breakdown: Vec<String> = result
        .requests_by_type
        .iter()
        .map(|(k, v)| format!("{v} {k}"))
        .collect();
    lines.push(format!(
        "  Requests: {} total ({})",
        result.total_requests,
        breakdown.join(", ")
    ));
    lines.push(format!(
        "  API calls: {} batchUpdate calls in {}ms",
        result.batch_update.total_api_calls, result.batch_update.total_elapsed_ms
    ));
    let p = &result.batch_update.phases;
    if p.delete.requests > 0 {
        lines.push(format!(
            "    Delete phase: {} requests, {} calls, {}ms",
            p.delete.requests, p.delete.api_calls, p.delete.elapsed_ms
        ));
    }
    if p.insert.requests > 0 {
        lines.push(format!(
            "    Insert phase: {} requests, {} calls, {}ms",
            p.insert.requests, p.insert.api_calls, p.insert.elapsed_ms
        ));
    }
    if p.format.requests > 0 {
        lines.push(format!(
            "    Format phase: {} requests, {} calls, {}ms",
            p.format.requests, p.format.api_calls, p.format.elapsed_ms
        ));
    }
    lines.join("\n")
}

pub async fn extract_markdown(
    docs: &DocsApi,
    document_id: &str,
    tab_id: Option<&str>,
) -> ToolResult<String> {
    let doc = docs
        .get(
            document_id,
            DocumentGetOptions {
                include_tabs_content: tab_id.map(|_| true),
                fields: Some(if tab_id.is_some() {
                    "title,documentId,tabs(tabProperties,childTabs,documentTab(body,documentStyle,namedStyles,lists,inlineObjects,positionedObjects))".to_string()
                } else {
                    "title,documentId,body,documentStyle,namedStyles,lists,inlineObjects,positionedObjects".to_string()
                }),
                ..Default::default()
            },
        )
        .await?;

    if let Some(tid) = tab_id {
        let target_tab = find_tab_by_id(&doc, tid).ok_or_else(|| {
            ToolError::user(format!("Tab with ID \"{tid}\" not found in document."))
        })?;
        let dt = target_tab.get("documentTab").ok_or_else(|| {
            ToolError::user(format!(
                "Tab \"{tid}\" does not have content (may not be a document tab)."
            ))
        })?;
        return Ok(docs_json_to_markdown(&json!({
            "body": dt.get("body"),
            "lists": dt.get("lists"),
        })));
    }

    Ok(docs_json_to_markdown(&json!({
        "body": doc.get("body"),
        "lists": doc.get("lists"),
    })))
}

pub async fn insert_markdown(
    docs: &DocsApi,
    document_id: &str,
    markdown: &str,
    opts: InsertMarkdownOptions,
) -> ToolResult<InsertMarkdownResult> {
    let overall_start = Instant::now();
    let start_index = opts.start_index.unwrap_or(1);

    let parse_start = Instant::now();
    let requests = convert_markdown_to_requests(
        markdown,
        start_index,
        opts.tab_id.as_deref(),
        ConversionOptions {
            first_heading_as_title: opts.first_heading_as_title,
        },
    )?;
    let parse_elapsed_ms = parse_start.elapsed().as_millis() as u64;

    let mut requests_by_type = BTreeMap::new();
    for r in &requests {
        if let Some(key) = r.as_object().and_then(|o| o.keys().next()) {
            *requests_by_type.entry(key.clone()).or_insert(0) += 1;
        }
    }

    if requests.is_empty() {
        return Ok(InsertMarkdownResult {
            total_requests: 0,
            requests_by_type,
            parse_elapsed_ms,
            batch_update: BatchUpdateMetadata::default(),
            total_elapsed_ms: overall_start.elapsed().as_millis() as u64,
        });
    }

    let batch_update = execute_batch_update_with_splitting(
        docs,
        document_id,
        &requests,
        BatchUpdateOptions {
            suggest_mode: opts.suggest_mode,
        },
    )
    .await?;

    Ok(InsertMarkdownResult {
        total_requests: requests.len(),
        requests_by_type,
        parse_elapsed_ms,
        batch_update,
        total_elapsed_ms: overall_start.elapsed().as_millis() as u64,
    })
}
