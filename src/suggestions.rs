use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::google::docs::{DocsApi, DocumentGetOptions};
use crate::google::{ApiResult, GoogleApiError};

const COMMENTS_VIEW_MODE_INCLUDED: &str = "COMMENTS_VIEW_MODE_INCLUDED";
const COMMENT_UPDATE_ALL_SAVED: &str = "ALL_SAVED";
const COMMENT_UPDATE_NONE_REQUESTED: &str = "NO_UPDATES_REQUESTED";

const SUGGEST_MODE_UNSUPPORTED_REQUEST_KEYS: &[&str] = &[
    "addDocumentTab",
    "deleteTab",
    "updateDocumentTabProperties",
    "createNamedRange",
    "deleteNamedRange",
    "deleteNamedRangeByName",
    "updateTableColumnProperties",
    "createHeader",
    "createFooter",
];

const UNSUPPORTED_DOC_STYLE_KEYS: &[&str] = &[
    "documentMode",
    "useEvenPageHeaderFooter",
    "useFirstPageHeaderFooter",
];

pub fn validate_suggest_mode_requests(requests: &[Value]) -> Option<String> {
    let mut problems = Vec::new();
    for (i, req) in requests.iter().enumerate() {
        let Some(obj) = req.as_object() else {
            continue;
        };
        for key in obj.keys() {
            if SUGGEST_MODE_UNSUPPORTED_REQUEST_KEYS.contains(&key.as_str()) {
                problems.push(format!("request {i} ('{key}') cannot run in suggest mode"));
            }
            if key == "updateDocumentStyle" {
                if let Some(style) = obj
                    .get("updateDocumentStyle")
                    .and_then(|v| v.get("documentStyle"))
                    .and_then(|v| v.as_object())
                {
                    let bad: Vec<&str> = style
                        .keys()
                        .map(|k| k.as_str())
                        .filter(|k| UNSUPPORTED_DOC_STYLE_KEYS.contains(k))
                        .collect();
                    if !bad.is_empty() {
                        problems.push(format!(
                            "request {i} ('updateDocumentStyle') sets {}, which cannot be suggested",
                            bad.join(", ")
                        ));
                    }
                }
            }
        }
    }

    if problems.is_empty() {
        None
    } else {
        Some(format!(
            "suggestMode=true but this batch includes operations the Docs API cannot apply as suggestions: {}. Remove them or run with suggestMode=false.",
            problems.join("; ")
        ))
    }
}

fn is_comments_view_mode_error(err: &GoogleApiError) -> bool {
    if err.status != Some(400) {
        return false;
    }
    let text = format!(
        "{} {}",
        err.message,
        err.raw_body.as_deref().unwrap_or_default()
    )
    .to_ascii_lowercase();
    text.contains("comments_view_mode") || text.contains("commentsviewmode")
}

pub fn describe_comment_update_state(comment_state: Option<&str>, all_noops: bool) -> String {
    if comment_state == Some(COMMENT_UPDATE_ALL_SAVED) {
        return " Applied as suggested edits (comment_update_state: ALL_SAVED).".to_string();
    }
    if comment_state == Some(COMMENT_UPDATE_NONE_REQUESTED) && all_noops {
        return " No suggestion updates were required (comment_update_state: NO_UPDATES_REQUESTED, nothing matched).".to_string();
    }
    let rendered = comment_state.unwrap_or("MISSING");
    format!(
        " WARNING: the API did not confirm suggestion threads were saved (comment_update_state: {rendered}). \
         The edits may be LIVE rather than pending. Verify with listSuggestions, and undo in the Docs UI (Edit > Undo) if they were not meant to be live."
    )
}

pub fn describe_suggestion_responses(responses: Option<&[Value]>) -> String {
    let Some(resps) = responses else {
        return String::new();
    };
    if resps.is_empty() {
        return String::new();
    }

    let fields = [
        ("createdSuggestionIds", "created"),
        ("updatedSummarySuggestionIds", "updated"),
        ("deletedSuggestionIds", "deleted"),
        ("acceptedSuggestionIds", "accepted"),
        ("rejectedSuggestionIds", "rejected"),
    ];

    let mut parts = Vec::new();
    for (field, label) in fields {
        let mut ids = BTreeSet::new();
        for r in resps {
            if let Some(arr) = r.get(field).and_then(|v| v.as_array()) {
                for id in arr.iter().filter_map(|v| v.as_str()) {
                    ids.insert(id.to_string());
                }
            }
        }
        if !ids.is_empty() {
            parts.push(format!("{label}: {}", ids.len()));
        }
    }

    if parts.is_empty() {
        String::new()
    } else {
        format!(" Suggestion results: {}.", parts.join(", "))
    }
}

pub fn suggest_mode_note(
    comment_state: Option<&str>,
    suggestion_responses: Option<&[Value]>,
    all_noops: bool,
) -> String {
    format!(
        "{}{}",
        describe_comment_update_state(comment_state, all_noops),
        describe_suggestion_responses(suggestion_responses)
    )
}

#[derive(Debug, Clone)]
pub struct CollectedSuggestion {
    pub types: Vec<String>,
    pub text_preview: String,
    pub tab_id: Option<String>,
    pub author: Option<String>,
    pub create_time: Option<String>,
}

struct MarkerAcc {
    types: BTreeSet<String>,
    text_preview: String,
    tab_id: Option<String>,
}

const CHANGE_MAPS: &[(&str, &str)] = &[
    ("suggestedTextStyleChanges", "style"),
    ("suggestedParagraphStyleChanges", "paragraph-style"),
    ("suggestedBulletChanges", "bullet"),
    ("suggestedPositionedObjectIds", "positioned-object"),
    ("suggestedTableRowStyleChanges", "table-row-style"),
    ("suggestedTableCellStyleChanges", "table-cell-style"),
    ("suggestedDocumentStyleChanges", "document-style"),
    ("suggestedNamedStylesChanges", "named-styles"),
    ("suggestedListPropertiesChanges", "list-properties"),
    (
        "suggestedInlineObjectPropertiesChanges",
        "inline-object-properties",
    ),
    (
        "suggestedPositionedObjectPropertiesChanges",
        "positioned-object-properties",
    ),
];

fn collect_markers(
    node: &Value,
    acc: &mut BTreeMap<String, MarkerAcc>,
    tab_id: Option<&str>,
    preview: &str,
    accumulate: bool,
) {
    let Some(obj) = node.as_object() else {
        return;
    };
    let mut contributed = BTreeSet::new();

    let mut record = |sid: &str, label: &str| {
        let entry = acc.entry(sid.to_string()).or_insert_with(|| MarkerAcc {
            types: BTreeSet::new(),
            text_preview: String::new(),
            tab_id: tab_id.map(ToString::to_string),
        });
        entry.types.insert(label.to_string());
        if !preview.is_empty() && !contributed.contains(sid) {
            contributed.insert(sid.to_string());
            if accumulate {
                entry.text_preview.push_str(preview);
            } else if entry.text_preview.is_empty() {
                entry.text_preview = preview.to_string();
            }
        }
    };

    for (field, label) in [
        ("suggestedInsertionIds", "insertion"),
        ("suggestedDeletionIds", "deletion"),
    ] {
        if let Some(arr) = obj.get(field).and_then(|v| v.as_array()) {
            for sid in arr.iter().filter_map(|v| v.as_str()) {
                record(sid, label);
            }
        }
    }

    if let Some(single) = obj
        .get("suggestedInsertionId")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    {
        record(single, "insertion");
    }

    for (field, label) in CHANGE_MAPS {
        if let Some(map) = obj.get(*field).and_then(|v| v.as_object()) {
            for sid in map.keys() {
                record(sid, label);
            }
        }
    }
}

fn collect_from_elements(
    elements: &[Value],
    acc: &mut BTreeMap<String, MarkerAcc>,
    tab_id: Option<&str>,
) {
    for el in elements {
        if let Some(sb) = el.get("sectionBreak") {
            collect_markers(sb, acc, tab_id, "", false);
        }
        if let Some(toc) = el.get("tableOfContents") {
            collect_markers(toc, acc, tab_id, "", false);
            if let Some(content) = toc.get("content").and_then(|v| v.as_array()) {
                collect_from_elements(content, acc, tab_id);
            }
        }
        if let Some(para) = el.get("paragraph") {
            let mut text = String::new();
            if let Some(pes) = para.get("elements").and_then(|v| v.as_array()) {
                for pe in pes {
                    if let Some(obj) = pe.as_object() {
                        for val in obj.values() {
                            if let Some(c) = val.get("content").and_then(|v| v.as_str()) {
                                text.push_str(c);
                                break;
                            }
                        }
                    }
                }
            }
            collect_markers(para, acc, tab_id, &text, false);
            if let Some(pes) = para.get("elements").and_then(|v| v.as_array()) {
                for pe in pes {
                    if let Some(obj) = pe.as_object() {
                        for sub in obj.values() {
                            if sub.is_object() {
                                let content =
                                    sub.get("content").and_then(|v| v.as_str()).unwrap_or("");
                                collect_markers(sub, acc, tab_id, content, true);
                            }
                        }
                    }
                }
            }
        }
        if let Some(table) = el.get("table") {
            collect_markers(table, acc, tab_id, "", false);
            if let Some(rows) = table.get("tableRows").and_then(|v| v.as_array()) {
                for row in rows {
                    collect_markers(row, acc, tab_id, "", false);
                    if let Some(cells) = row.get("tableCells").and_then(|v| v.as_array()) {
                        for cell in cells {
                            collect_markers(cell, acc, tab_id, "", false);
                            if let Some(content) = cell.get("content").and_then(|v| v.as_array()) {
                                collect_from_elements(content, acc, tab_id);
                            }
                        }
                    }
                }
            }
        }
    }
}

fn collect_container(
    container: &Value,
    acc: &mut BTreeMap<String, MarkerAcc>,
    tab_id: Option<&str>,
) {
    collect_markers(container, acc, tab_id, "", false);
    if let Some(content) = container
        .get("body")
        .and_then(|b| b.get("content"))
        .and_then(|v| v.as_array())
    {
        collect_from_elements(content, acc, tab_id);
    }
    for seg_key in ["headers", "footers", "footnotes"] {
        if let Some(map) = container.get(seg_key).and_then(|v| v.as_object()) {
            for seg in map.values() {
                if let Some(content) = seg.get("content").and_then(|v| v.as_array()) {
                    collect_from_elements(content, acc, tab_id);
                }
            }
        }
    }
    for res_key in ["lists", "inlineObjects", "positionedObjects"] {
        if let Some(map) = container.get(res_key).and_then(|v| v.as_object()) {
            for res in map.values() {
                collect_markers(res, acc, tab_id, "", false);
            }
        }
    }
}

fn walk_tabs(tab: &Value, acc: &mut BTreeMap<String, MarkerAcc>) {
    let tab_id = tab
        .get("tabProperties")
        .and_then(|p| p.get("tabId"))
        .and_then(|v| v.as_str());
    if let Some(doc_tab) = tab.get("documentTab") {
        collect_container(doc_tab, acc, tab_id);
    }
    if let Some(children) = tab.get("childTabs").and_then(|v| v.as_array()) {
        for child in children {
            walk_tabs(child, acc);
        }
    }
}

pub struct FetchSuggestionsResult {
    pub suggestions: BTreeMap<String, CollectedSuggestion>,
    pub preview_degraded: bool,
}

pub async fn fetch_doc_suggestions(
    docs: &DocsApi,
    document_id: &str,
    include_threads: bool,
) -> ApiResult<FetchSuggestionsResult> {
    let opts = DocumentGetOptions {
        include_tabs_content: Some(true),
        suggestions_view_mode: Some("SUGGESTIONS_INLINE".to_string()),
        comments_view_mode: include_threads.then(|| COMMENTS_VIEW_MODE_INCLUDED.to_string()),
        ..Default::default()
    };

    let doc = match docs.get(document_id, opts).await {
        Ok(d) => d,
        Err(err) if include_threads && is_comments_view_mode_error(&err) => {
            let fallback_doc = docs
                .get(
                    document_id,
                    DocumentGetOptions {
                        include_tabs_content: Some(true),
                        suggestions_view_mode: Some("SUGGESTIONS_INLINE".to_string()),
                        ..Default::default()
                    },
                )
                .await?;
            let mut markers = BTreeMap::new();
            collect_container(&fallback_doc, &mut markers, None);
            if let Some(tabs) = fallback_doc.get("tabs").and_then(|v| v.as_array()) {
                for tab in tabs {
                    walk_tabs(tab, &mut markers);
                }
            }
            let suggestions = markers
                .into_iter()
                .map(|(sid, m)| {
                    (
                        sid,
                        CollectedSuggestion {
                            types: m.types.into_iter().collect(),
                            text_preview: m.text_preview,
                            tab_id: m.tab_id,
                            author: None,
                            create_time: None,
                        },
                    )
                })
                .collect();
            return Ok(FetchSuggestionsResult {
                suggestions,
                preview_degraded: true,
            });
        }
        Err(err) => return Err(err),
    };

    let mut markers = BTreeMap::new();
    collect_container(&doc, &mut markers, None);
    if let Some(tabs) = doc.get("tabs").and_then(|v| v.as_array()) {
        for tab in tabs {
            walk_tabs(tab, &mut markers);
        }
    }

    let Some(threads) = doc.get("suggestions").and_then(|v| v.as_array()) else {
        let suggestions = markers
            .into_iter()
            .map(|(sid, m)| {
                (
                    sid,
                    CollectedSuggestion {
                        types: m.types.into_iter().collect(),
                        text_preview: m.text_preview,
                        tab_id: m.tab_id,
                        author: None,
                        create_time: None,
                    },
                )
            })
            .collect();
        return Ok(FetchSuggestionsResult {
            suggestions,
            preview_degraded: true,
        });
    };

    let mut out = BTreeMap::new();
    for t in threads {
        if t.get("status").and_then(|v| v.as_str()) != Some("OPEN") {
            continue;
        }
        let Some(sid) = t.get("suggestionId").and_then(|v| v.as_str()) else {
            continue;
        };
        let m = markers.get(sid);
        let author = t
            .get("headPost")
            .and_then(|hp| hp.get("author"))
            .and_then(|a| {
                a.get("displayName")
                    .and_then(|v| v.as_str())
                    .map(ToString::to_string)
                    .or_else(|| {
                        if a.get("anonymous").and_then(|v| v.as_bool()) == Some(true) {
                            Some("Anonymous".to_string())
                        } else {
                            None
                        }
                    })
            });
        let text_preview = t
            .get("summaryText")
            .and_then(|v| v.as_str())
            .map(ToString::to_string)
            .or_else(|| m.map(|m| m.text_preview.clone()))
            .unwrap_or_default();

        out.insert(
            sid.to_string(),
            CollectedSuggestion {
                types: m.map(|m| m.types.iter().cloned().collect()).unwrap_or_default(),
                text_preview,
                tab_id: m.and_then(|m| m.tab_id.clone()),
                author,
                create_time: t
                    .get("headPost")
                    .and_then(|hp| hp.get("createTime"))
                    .and_then(|v| v.as_str())
                    .map(ToString::to_string),
            },
        );
    }

    Ok(FetchSuggestionsResult {
        suggestions: out,
        preview_degraded: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn validates_unsupported_suggest_requests() {
        assert!(validate_suggest_mode_requests(&[json!({"insertText": {"text": "hi"}})]).is_none());
        let err = validate_suggest_mode_requests(&[json!({"addDocumentTab": {}})]).unwrap();
        assert!(err.contains("addDocumentTab"));
        let err2 = validate_suggest_mode_requests(&[json!({
            "updateDocumentStyle": { "documentStyle": { "documentMode": "PAGELESS" } }
        })])
        .unwrap();
        assert!(err2.contains("documentMode"));
    }

    #[test]
    fn describes_comment_update_states() {
        assert!(describe_comment_update_state(Some("ALL_SAVED"), false).contains("ALL_SAVED"));
        assert!(
            describe_comment_update_state(Some("NO_UPDATES_REQUESTED"), true)
                .contains("NO_UPDATES_REQUESTED")
        );
        assert!(describe_comment_update_state(None, false).contains("WARNING"));
    }
}
