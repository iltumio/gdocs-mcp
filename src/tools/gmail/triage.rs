use std::collections::HashMap;
use std::sync::OnceLock;

use futures_util::future::join_all;
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::error::ToolError;
use crate::mcp::{ToolContext, ToolRegistry};

use super::helpers::{
    copy_if_present, extract_domain, extract_message_body, find_header_value, optional_int_range,
    optional_string, payload_headers, pretty_json, require_strict_object,
};

// "reschedul" is intentionally truncated to catch both "reschedule" and "rescheduling".
fn meeting_keyword_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)\b(meeting|call|invite|invitation|calendar|schedule|reschedul|zoom|google meet|teams)\b",
        )
        .unwrap()
    })
}

fn action_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)\b(please|could you|can you|let me know|need|review|approve|sign|deadline|by (mon|tue|wed|thu|fri|sat|sun|today|tomorrow|next week|eod|cob))\b",
        )
        .unwrap()
    })
}

fn html_strip_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"<style[\s\S]*?</style>|<script[\s\S]*?</script>|<[^>]+>").unwrap()
    })
}

fn whitespace_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\s+").unwrap())
}

fn extract_text_body(payload: Option<&Value>) -> String {
    let body = extract_message_body(payload);
    if !body.text.is_empty() {
        return body.text;
    }
    // No text/plain part — strip HTML tags as a best-effort fallback so the
    // heuristic regexes still have something to match against.
    html_strip_regex().replace_all(&body.html, " ").into_owned()
}

fn truncate(text: &str, max: usize) -> String {
    let collapsed = whitespace_regex().replace_all(text, " ");
    let collapsed = collapsed.trim();
    if collapsed.chars().count() <= max {
        return collapsed.to_string();
    }
    let prefix: String = collapsed.chars().take(max).collect();
    format!("{prefix}…")
}

pub fn register_triage_inbox(registry: &mut ToolRegistry) {
    registry.add(
        "triageInbox",
        "Composite tool: fetches the user's most recent unread Gmail messages with full content and heuristic categorization in a single call. Returns headers, body excerpts, labels, plus per-message signals (newsletter, meeting reference, contains question, action requested) AND aggregate stats (total unread, top senders, breakdown by category). Designed for AI inbox triage workflows — use the returned data to decide which messages need a reply, can be archived, or warrant a draft response. Pairs naturally with createDraft, modifyMessageLabels, and trashMessage.",
        json!({
            "type": "object",
            "properties": {
                "maxResults": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 50,
                    "default": 20,
                    "description": "How many unread messages to triage in one pass (1-50). Defaults to 20."
                },
                "additionalQuery": {
                    "type": "string",
                    "description": "Optional Gmail query appended to \"is:unread\", e.g. \"newer_than:2d\" or \"-from:notifications@\"."
                },
                "bodyExcerptLength": {
                    "type": "integer",
                    "minimum": 0,
                    "maximum": 2000,
                    "default": 400,
                    "description": "Max characters of body text to include per message (0 to skip bodies)."
                }
            },
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let obj = require_strict_object(
                &args,
                &["maxResults", "additionalQuery", "bodyExcerptLength"],
            )?;
            let max_results = optional_int_range(obj, "maxResults", 1, 50, 20)?;
            let additional_query = optional_string(obj, "additionalQuery")?;
            let body_excerpt_length =
                optional_int_range(obj, "bodyExcerptLength", 0, 2000, 400)? as usize;

            let gmail = ctx.google().gmail();
            let query = match additional_query.as_deref() {
                Some(aq) if !aq.is_empty() => format!("is:unread {aq}"),
                _ => "is:unread".to_string(),
            };
            tracing::info!("Triaging inbox (max={}, q=\"{}\")", max_results, query);

            let list_response = gmail
                .messages_list(&[
                    ("maxResults", max_results.to_string()),
                    ("q", query),
                ])
                .await
                .map_err(|err| {
                    tracing::error!("Error triaging inbox: {}", err.message);
                    match err.status {
                        Some(401) => ToolError::user(
                            "Gmail authorization failed. Re-authorize to grant the gmail.modify scope.",
                        ),
                        Some(403) => ToolError::user(
                            "Permission denied. Confirm the gmail.modify scope was granted.",
                        ),
                        _ => ToolError::user(format!("Failed to triage inbox: {}", err.message)),
                    }
                })?;

            let total_unread = list_response
                .get("resultSizeEstimate")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let message_refs = list_response
                .get("messages")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();

            if message_refs.is_empty() {
                return pretty_json(&json!({
                    "summary": {
                        "totalUnread": total_unread,
                        "fetched": 0,
                        "topSenders": [],
                        "newsletterCount": 0,
                        "meetingReferenceCount": 0,
                        "questionCount": 0,
                        "actionRequestedCount": 0,
                    },
                    "messages": [],
                }));
            }

            // join_all (equivalent to Promise.allSettled) so a single failed message
            // fetch doesn't kill the whole triage — partial results are still actionable.
            let fetch_futs = message_refs.iter().map(|mref| {
                let gmail_ref = gmail.clone();
                let id = mref
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                async move {
                    gmail_ref
                        .messages_get(&id, &[("format", "full".to_string())])
                        .await
                }
            });

            let settled = join_all(fetch_futs).await;
            let mut failed_fetches = 0usize;
            let mut detailed: Vec<Value> = Vec::new();
            for res in settled {
                match res {
                    Ok(msg) => detailed.push(msg),
                    Err(_) => failed_fetches += 1,
                }
            }

            let mut sender_counts: HashMap<String, usize> = HashMap::new();
            let mut newsletter_count = 0usize;
            let mut meeting_reference_count = 0usize;
            let mut question_count = 0usize;
            let mut action_requested_count = 0usize;

            let messages: Vec<Value> = detailed
                .iter()
                .map(|msg| {
                    let headers = payload_headers(msg);
                    let from = find_header_value(headers, "From");
                    let subject = find_header_value(headers, "Subject")
                        .unwrap_or_else(|| "(no subject)".to_string());
                    // Standard newsletter headers per RFC 2369 (List-Unsubscribe) and RFC 2919 (List-Id).
                    let has_unsubscribe = find_header_value(headers, "List-Unsubscribe").is_some()
                        || find_header_value(headers, "List-Id").is_some();
                    let text = if body_excerpt_length > 0 {
                        extract_text_body(msg.get("payload"))
                    } else {
                        String::new()
                    };
                    let body_excerpt = if body_excerpt_length > 0 {
                        truncate(&text, body_excerpt_length)
                    } else {
                        String::new()
                    };
                    let search_surface = format!("{subject} {text}");

                    let contains_meeting_reference =
                        meeting_keyword_regex().is_match(&search_surface);
                    let contains_question = search_surface.contains('?');
                    let action_requested = action_regex().is_match(&search_surface);

                    if let Some(ref sender) = from {
                        *sender_counts.entry(sender.clone()).or_insert(0) += 1;
                    }
                    if has_unsubscribe {
                        newsletter_count += 1;
                    }
                    if contains_meeting_reference {
                        meeting_reference_count += 1;
                    }
                    if contains_question {
                        question_count += 1;
                    }
                    if action_requested {
                        action_requested_count += 1;
                    }

                    let domain = extract_domain(from.as_deref());

                    let mut entry = Map::new();
                    copy_if_present(&mut entry, msg, "id");
                    copy_if_present(&mut entry, msg, "threadId");
                    entry.insert(
                        "from".to_string(),
                        from.map(Value::String).unwrap_or(Value::Null),
                    );
                    entry.insert(
                        "domain".to_string(),
                        domain.map(Value::String).unwrap_or(Value::Null),
                    );
                    entry.insert(
                        "to".to_string(),
                        find_header_value(headers, "To")
                            .map(Value::String)
                            .unwrap_or(Value::Null),
                    );
                    entry.insert("subject".to_string(), Value::String(subject));
                    entry.insert(
                        "date".to_string(),
                        find_header_value(headers, "Date")
                            .map(Value::String)
                            .unwrap_or(Value::Null),
                    );
                    entry.insert(
                        "snippet".to_string(),
                        Value::String(
                            msg.get("snippet")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                        ),
                    );
                    entry.insert("bodyExcerpt".to_string(), Value::String(body_excerpt));
                    entry.insert(
                        "labels".to_string(),
                        msg.get("labelIds")
                            .cloned()
                            .unwrap_or_else(|| Value::Array(Vec::new())),
                    );
                    entry.insert("isNewsletter".to_string(), Value::Bool(has_unsubscribe));
                    entry.insert(
                        "containsMeetingReference".to_string(),
                        Value::Bool(contains_meeting_reference),
                    );
                    entry.insert("containsQuestion".to_string(), Value::Bool(contains_question));
                    entry.insert("actionRequested".to_string(), Value::Bool(action_requested));
                    Value::Object(entry)
                })
                .collect();

            let mut top_senders_vec: Vec<(String, usize)> = sender_counts.into_iter().collect();
            top_senders_vec.sort_by_key(|sender| std::cmp::Reverse(sender.1));
            let top_senders: Vec<Value> = top_senders_vec
                .into_iter()
                .take(5)
                .map(|(from, count)| json!({ "from": from, "count": count }))
                .collect();

            pretty_json(&json!({
                "summary": {
                    "totalUnread": total_unread,
                    "fetched": messages.len(),
                    "failedFetches": failed_fetches,
                    "topSenders": top_senders,
                    "newsletterCount": newsletter_count,
                    "meetingReferenceCount": meeting_reference_count,
                    "questionCount": question_count,
                    "actionRequestedCount": action_requested_count,
                },
                "messages": messages,
            }))
        },
    );
}
