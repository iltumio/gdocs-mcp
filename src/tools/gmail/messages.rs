use futures_util::future::try_join_all;
use serde_json::{Map, Value, json};

use crate::error::ToolError;
use crate::mcp::{ToolContext, ToolRegistry};

use super::helpers::{
    ComposeError, DraftRequestArgs, collect_attachments, copy_if_present, extract_message_body,
    find_header_value, optional_bool, optional_int_range, optional_string, optional_string_array,
    payload_headers, prepare_mime_request, pretty_json, require_strict_object, require_string,
    require_to_recipients, to_parameter_schema,
};

pub fn register_message_tools(registry: &mut ToolRegistry) {
    register_list_messages(registry);
    register_get_message(registry);
}

pub fn register_message_action_tools(registry: &mut ToolRegistry) {
    register_send_email(registry);
    register_trash_message(registry);
    register_modify_message_labels(registry);
    register_list_labels(registry);
}

fn register_list_messages(registry: &mut ToolRegistry) {
    registry.add(
        "listMessages",
        "Lists Gmail messages for the authenticated user. Supports the full Gmail search syntax via the q parameter (e.g. \"is:unread\", \"from:alice@example.com\", \"subject:invoice newer_than:7d\"). Returns message IDs with sender, subject, date, and snippet for each result.",
        json!({
            "type": "object",
            "properties": {
                "maxResults": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 100,
                    "default": 10,
                    "description": "Maximum number of messages to return (1-100). Defaults to 10."
                },
                "q": {
                    "type": "string",
                    "description": "Gmail search query using the same syntax as the Gmail search box. Examples: \"is:unread\", \"from:boss@acme.com\", \"has:attachment newer_than:3d\"."
                },
                "labelIds": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Only return messages with these label IDs (e.g. [\"INBOX\"], [\"STARRED\"]). Use listLabels to discover custom label IDs."
                },
                "includeSpamTrash": {
                    "type": "boolean",
                    "default": false,
                    "description": "If true, also include messages from SPAM and TRASH."
                }
            },
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let obj = require_strict_object(
                &args,
                &["maxResults", "q", "labelIds", "includeSpamTrash"],
            )?;
            let max_results = optional_int_range(obj, "maxResults", 1, 100, 10)?;
            let q = optional_string(obj, "q")?;
            let label_ids = optional_string_array(obj, "labelIds")?;
            let include_spam_trash = optional_bool(obj, "includeSpamTrash", false)?;

            let gmail = ctx.google().gmail();
            tracing::info!(
                "Listing Gmail messages (max={}, q={}, labels={})",
                max_results,
                q.as_deref().unwrap_or("none"),
                label_ids
                    .as_ref()
                    .map(|l| l.join(","))
                    .unwrap_or_else(|| "none".to_string())
            );

            let mut query: Vec<(&str, String)> = vec![
                ("maxResults", max_results.to_string()),
                ("includeSpamTrash", include_spam_trash.to_string()),
            ];
            if let Some(ref q_val) = q {
                query.push(("q", q_val.clone()));
            }
            if let Some(ref labels) = label_ids {
                for label in labels {
                    query.push(("labelIds", label.clone()));
                }
            }

            let list_response = gmail.messages_list(&query).await.map_err(|err| {
                tracing::error!("Error listing Gmail messages: {}", err.message);
                match err.status {
                    Some(401) => ToolError::user(
                        "Gmail authorization failed. Re-authorize the MCP server (scopes may have changed).",
                    ),
                    Some(403) => ToolError::user(
                        "Permission denied. Confirm the Gmail API is enabled and the gmail.modify scope was granted during consent.",
                    ),
                    _ => ToolError::user(format!("Failed to list Gmail messages: {}", err.message)),
                }
            })?;

            let message_refs = list_response
                .get("messages")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();

            if message_refs.is_empty() {
                return pretty_json(&json!({
                    "messages": [],
                    "resultSizeEstimate": list_response.get("resultSizeEstimate").and_then(Value::as_u64).unwrap_or(0),
                    "nextPageToken": list_response.get("nextPageToken").cloned().unwrap_or(Value::Null),
                }));
            }

            let meta_query = [
                ("format", "metadata".to_string()),
                ("metadataHeaders", "From".to_string()),
                ("metadataHeaders", "To".to_string()),
                ("metadataHeaders", "Subject".to_string()),
                ("metadataHeaders", "Date".to_string()),
            ];

            let detail_futs = message_refs.iter().map(|mref| {
                let gmail_ref = gmail.clone();
                let id = mref
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let q = meta_query.clone();
                async move { gmail_ref.messages_get(&id, &q).await }
            });

            let detailed = try_join_all(detail_futs).await.map_err(|err| {
                tracing::error!("Error listing Gmail messages: {}", err.message);
                match err.status {
                    Some(401) => ToolError::user(
                        "Gmail authorization failed. Re-authorize the MCP server (scopes may have changed).",
                    ),
                    Some(403) => ToolError::user(
                        "Permission denied. Confirm the Gmail API is enabled and the gmail.modify scope was granted during consent.",
                    ),
                    _ => ToolError::user(format!("Failed to list Gmail messages: {}", err.message)),
                }
            })?;

            let messages: Vec<Value> = detailed
                .iter()
                .map(|msg| {
                    let headers = payload_headers(msg);
                    let mut entry = Map::new();
                    copy_if_present(&mut entry, msg, "id");
                    copy_if_present(&mut entry, msg, "threadId");
                    entry.insert(
                        "labelIds".to_string(),
                        msg.get("labelIds")
                            .cloned()
                            .unwrap_or_else(|| Value::Array(Vec::new())),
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
                    entry.insert(
                        "from".to_string(),
                        find_header_value(headers, "From")
                            .map(Value::String)
                            .unwrap_or(Value::Null),
                    );
                    entry.insert(
                        "to".to_string(),
                        find_header_value(headers, "To")
                            .map(Value::String)
                            .unwrap_or(Value::Null),
                    );
                    entry.insert(
                        "subject".to_string(),
                        find_header_value(headers, "Subject")
                            .map(Value::String)
                            .unwrap_or(Value::Null),
                    );
                    entry.insert(
                        "date".to_string(),
                        find_header_value(headers, "Date")
                            .map(Value::String)
                            .unwrap_or(Value::Null),
                    );
                    Value::Object(entry)
                })
                .collect();

            let result_size_estimate = list_response
                .get("resultSizeEstimate")
                .and_then(Value::as_u64)
                .unwrap_or(messages.len() as u64);

            pretty_json(&json!({
                "messages": messages,
                "resultSizeEstimate": result_size_estimate,
                "nextPageToken": list_response.get("nextPageToken").cloned().unwrap_or(Value::Null),
            }))
        },
    );
}

fn register_get_message(registry: &mut ToolRegistry) {
    registry.add(
        "getMessage",
        "Fetches a single Gmail message by ID with headers, decoded plain-text body, HTML body, and a list of attachments (metadata only). Use listMessages to discover message IDs.",
        json!({
            "type": "object",
            "properties": {
                "messageId": {
                    "type": "string",
                    "description": "The Gmail message ID, typically from listMessages results."
                },
                "format": {
                    "type": "string",
                    "enum": ["full", "metadata", "minimal"],
                    "default": "full",
                    "description": "\"full\" returns headers + body + attachments; \"metadata\" returns headers only; \"minimal\" returns just labels/snippet."
                }
            },
            "required": ["messageId"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let obj = require_strict_object(&args, &["messageId", "format"])?;
            let message_id = require_string(obj, "messageId")?;
            let format = optional_string(obj, "format")?.unwrap_or_else(|| "full".to_string());
            if !matches!(format.as_str(), "full" | "metadata" | "minimal") {
                return Err(ToolError::user(format!(
                    "Invalid format '{format}'. Expected one of: full, metadata, minimal."
                )));
            }

            let gmail = ctx.google().gmail();
            tracing::info!("Getting Gmail message {} (format={})", message_id, format);

            let msg = gmail
                .messages_get(&message_id, &[("format", format.clone())])
                .await
                .map_err(|err| {
                    tracing::error!("Error getting Gmail message: {}", err.message);
                    match err.status {
                        Some(404) => {
                            ToolError::user(format!("Gmail message not found (ID: {message_id})."))
                        }
                        Some(403) => ToolError::user(
                            "Permission denied. Confirm the gmail.modify scope was granted.",
                        ),
                        _ => ToolError::user(format!("Failed to get Gmail message: {}", err.message)),
                    }
                })?;

            let mut base = Map::new();
            copy_if_present(&mut base, &msg, "id");
            copy_if_present(&mut base, &msg, "threadId");
            base.insert(
                "labelIds".to_string(),
                msg.get("labelIds")
                    .cloned()
                    .unwrap_or_else(|| Value::Array(Vec::new())),
            );
            base.insert(
                "snippet".to_string(),
                Value::String(
                    msg.get("snippet")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                ),
            );
            copy_if_present(&mut base, &msg, "historyId");
            copy_if_present(&mut base, &msg, "internalDate");
            copy_if_present(&mut base, &msg, "sizeEstimate");

            if format == "minimal" {
                return pretty_json(&Value::Object(base));
            }

            let headers = payload_headers(&msg);
            let header_summary = json!({
                "from": find_header_value(headers, "From"),
                "to": find_header_value(headers, "To"),
                "cc": find_header_value(headers, "Cc"),
                "bcc": find_header_value(headers, "Bcc"),
                "subject": find_header_value(headers, "Subject"),
                "date": find_header_value(headers, "Date"),
                "messageIdHeader": find_header_value(headers, "Message-Id"),
            });
            base.insert("headers".to_string(), header_summary);

            if format == "metadata" {
                return pretty_json(&Value::Object(base));
            }

            let body = extract_message_body(msg.get("payload"));
            let attachments = collect_attachments(msg.get("payload"));
            base.insert(
                "body".to_string(),
                json!({ "text": body.text, "html": body.html }),
            );
            base.insert(
                "attachments".to_string(),
                serde_json::to_value(&attachments).unwrap_or_else(|_| Value::Array(Vec::new())),
            );

            pretty_json(&Value::Object(base))
        },
    );
}

fn register_send_email(registry: &mut ToolRegistry) {
    registry.add(
        "sendEmail",
        "Sends a plain-text email from the authenticated Gmail account. Supports cc/bcc and optional threading by passing replyToMessageId (which copies threadId and sets In-Reply-To/References so the reply lands in the same thread).",
        json!({
            "type": "object",
            "properties": {
                "to": to_parameter_schema(),
                "subject": {
                    "type": "string",
                    "description": "Email subject line."
                },
                "body": {
                    "type": "string",
                    "description": "Plain-text body of the email."
                },
                "cc": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional list of Cc recipients."
                },
                "bcc": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional list of Bcc recipients."
                },
                "replyToMessageId": {
                    "type": "string",
                    "description": "Optional Gmail message ID to reply to. When set, the new email is threaded with the original and uses In-Reply-To/References headers."
                }
            },
            "required": ["to", "subject", "body"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let obj = require_strict_object(
                &args,
                &["to", "subject", "body", "cc", "bcc", "replyToMessageId"],
            )?;
            let to = require_to_recipients(obj)?;
            let subject = require_string(obj, "subject")?;
            let body = require_string(obj, "body")?;
            let cc = optional_string_array(obj, "cc")?;
            let bcc = optional_string_array(obj, "bcc")?;
            let reply_to_message_id = optional_string(obj, "replyToMessageId")?;

            let gmail = ctx.google().gmail();

            // No attachments here: sendEmail goes out with no review, so files only
            // leave through a draft (createDraft / updateDraft).
            let draft_args = DraftRequestArgs {
                to,
                subject: subject.clone(),
                body,
                cc,
                bcc,
                reply_to_message_id: reply_to_message_id.clone(),
                draft_id: None,
                attachments: None,
            };

            let map_send_err = |err: crate::google::GoogleApiError| {
                tracing::error!("Error sending Gmail message: {}", err.message);
                match err.status {
                    Some(401) => ToolError::user(
                        "Gmail authorization failed. Re-authorize to grant the gmail.modify scope.",
                    ),
                    Some(403) => ToolError::user(
                        "Permission denied. The account does not have permission to send mail via this OAuth client.",
                    ),
                    Some(400) => ToolError::user(format!("Gmail rejected the message: {}", err.message)),
                    _ => ToolError::user(format!("Failed to send email: {}", err.message)),
                }
            };

            let prepared = prepare_mime_request(&gmail, &draft_args, ctx.is_remote)
                .await
                .map_err(|e| match e {
                    ComposeError::Attachment(te) => {
                        tracing::error!("Error sending Gmail message: {te}");
                        ToolError::user(format!("Failed to send email: {te}"))
                    }
                    ComposeError::Api(err) => map_send_err(err),
                })?;

            tracing::info!(
                "Sending Gmail message to {}{}",
                prepared.to_list.join(", "),
                reply_to_message_id
                    .as_deref()
                    .map(|id| format!(" (reply to {id})"))
                    .unwrap_or_default()
            );

            let send = gmail
                .messages_send(&prepared.message)
                .await
                .map_err(map_send_err)?;

            let mut out = Map::new();
            out.insert("success".to_string(), Value::Bool(true));
            copy_if_present(&mut out, &send, "id");
            copy_if_present(&mut out, &send, "threadId");
            out.insert(
                "labelIds".to_string(),
                send.get("labelIds")
                    .cloned()
                    .unwrap_or_else(|| Value::Array(Vec::new())),
            );
            out.insert("to".to_string(), json!(prepared.to_list));
            out.insert("subject".to_string(), Value::String(subject));
            out.insert(
                "message".to_string(),
                Value::String(format!("Email sent to {}.", prepared.to_list.join(", "))),
            );

            pretty_json(&Value::Object(out))
        },
    );
}

fn register_trash_message(registry: &mut ToolRegistry) {
    registry.add(
        "trashMessage",
        "Moves a Gmail message to Trash. This is the same as clicking Delete in the Gmail UI — reversible from the Trash folder for 30 days. Not a permanent delete.",
        json!({
            "type": "object",
            "properties": {
                "messageId": {
                    "type": "string",
                    "description": "The Gmail message ID to move to Trash."
                }
            },
            "required": ["messageId"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let obj = require_strict_object(&args, &["messageId"])?;
            let message_id = require_string(obj, "messageId")?;

            let gmail = ctx.google().gmail();
            tracing::info!("Trashing Gmail message {}", message_id);

            let response = gmail.messages_trash(&message_id).await.map_err(|err| {
                tracing::error!("Error trashing Gmail message: {}", err.message);
                match err.status {
                    Some(404) => {
                        ToolError::user(format!("Gmail message not found (ID: {message_id})."))
                    }
                    Some(403) => ToolError::user(
                        "Permission denied. Confirm the gmail.modify scope was granted.",
                    ),
                    _ => ToolError::user(format!("Failed to trash message: {}", err.message)),
                }
            })?;

            let mut out = Map::new();
            out.insert("success".to_string(), Value::Bool(true));
            copy_if_present(&mut out, &response, "id");
            copy_if_present(&mut out, &response, "threadId");
            out.insert(
                "labelIds".to_string(),
                response
                    .get("labelIds")
                    .cloned()
                    .unwrap_or_else(|| Value::Array(Vec::new())),
            );
            out.insert(
                "message".to_string(),
                Value::String(format!(
                    "Message {message_id} moved to Trash. Recoverable from the Trash folder in the Gmail UI."
                )),
            );

            pretty_json(&Value::Object(out))
        },
    );
}

fn register_modify_message_labels(registry: &mut ToolRegistry) {
    registry.add(
        "modifyMessageLabels",
        "Adds and/or removes labels on a Gmail message. Use this to star (add STARRED), archive (remove INBOX), mark read (remove UNREAD), or apply custom labels. Discover label IDs with listLabels. At least one of addLabelIds or removeLabelIds must be provided.",
        json!({
            "type": "object",
            "properties": {
                "messageId": {
                    "type": "string",
                    "description": "The Gmail message ID to modify."
                },
                "addLabelIds": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Label IDs to add (e.g. [\"STARRED\"], [\"IMPORTANT\"], or a custom label ID from listLabels)."
                },
                "removeLabelIds": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Label IDs to remove (e.g. [\"INBOX\"] to archive, [\"UNREAD\"] to mark as read)."
                }
            },
            "required": ["messageId"]
        }),
        |args: Value, ctx: ToolContext| async move {
            let obj = args
                .as_object()
                .ok_or_else(|| ToolError::user("Expected tool arguments to be a JSON object."))?;
            let message_id = require_string(obj, "messageId")?;
            let add_label_ids = optional_string_array(obj, "addLabelIds")?;
            let remove_label_ids = optional_string_array(obj, "removeLabelIds")?;

            let has_add = add_label_ids.as_ref().is_some_and(|v| !v.is_empty());
            let has_remove = remove_label_ids.as_ref().is_some_and(|v| !v.is_empty());
            if !has_add && !has_remove {
                return Err(ToolError::user(
                    "Provide at least one of addLabelIds or removeLabelIds.",
                ));
            }

            let gmail = ctx.google().gmail();
            tracing::info!(
                "Modifying labels on {} (add={}, remove={})",
                message_id,
                add_label_ids
                    .as_ref()
                    .map(|v| v.join(","))
                    .unwrap_or_else(|| "none".to_string()),
                remove_label_ids
                    .as_ref()
                    .map(|v| v.join(","))
                    .unwrap_or_else(|| "none".to_string())
            );

            let mut body = Map::new();
            if let Some(add) = add_label_ids {
                body.insert("addLabelIds".to_string(), json!(add));
            }
            if let Some(remove) = remove_label_ids {
                body.insert("removeLabelIds".to_string(), json!(remove));
            }

            let response = gmail
                .messages_modify(&message_id, &Value::Object(body))
                .await
                .map_err(|err| {
                    tracing::error!("Error modifying labels: {}", err.message);
                    match err.status {
                        Some(404) => ToolError::user(
                            "Gmail message or label not found. Verify messageId and label IDs (use listLabels).",
                        ),
                        Some(400) => ToolError::user(format!(
                            "Gmail rejected the label change: {}. Some system labels (e.g. DRAFT, SENT) cannot be applied manually.",
                            err.message
                        )),
                        Some(403) => ToolError::user(
                            "Permission denied. Confirm the gmail.modify scope was granted.",
                        ),
                        _ => ToolError::user(format!("Failed to modify labels: {}", err.message)),
                    }
                })?;

            let mut out = Map::new();
            out.insert("success".to_string(), Value::Bool(true));
            copy_if_present(&mut out, &response, "id");
            copy_if_present(&mut out, &response, "threadId");
            out.insert(
                "labelIds".to_string(),
                response
                    .get("labelIds")
                    .cloned()
                    .unwrap_or_else(|| Value::Array(Vec::new())),
            );
            out.insert(
                "message".to_string(),
                Value::String(format!("Labels updated on message {message_id}.")),
            );

            pretty_json(&Value::Object(out))
        },
    );
}

fn register_list_labels(registry: &mut ToolRegistry) {
    registry.add(
        "listLabels",
        "Lists all Gmail labels for the authenticated user, including system labels (INBOX, SENT, STARRED, UNREAD, etc.) and custom user-created labels. Use the returned IDs with modifyMessageLabels or listMessages labelIds filter.",
        json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let _ = require_strict_object(&args, &[])?;

            let gmail = ctx.google().gmail();
            tracing::info!("Listing Gmail labels");

            let response = gmail.labels_list().await.map_err(|err| {
                tracing::error!("Error listing Gmail labels: {}", err.message);
                match err.status {
                    Some(403) => ToolError::user(
                        "Permission denied. Confirm the gmail.modify scope was granted.",
                    ),
                    _ => ToolError::user(format!("Failed to list Gmail labels: {}", err.message)),
                }
            })?;

            let labels: Vec<Value> = response
                .get("labels")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .map(|label| {
                            let mut entry = Map::new();
                            copy_if_present(&mut entry, label, "id");
                            copy_if_present(&mut entry, label, "name");
                            copy_if_present(&mut entry, label, "type");
                            copy_if_present(&mut entry, label, "messageListVisibility");
                            copy_if_present(&mut entry, label, "labelListVisibility");
                            Value::Object(entry)
                        })
                        .collect()
                })
                .unwrap_or_default();

            let count = labels.len();
            pretty_json(&json!({ "labels": labels, "count": count }))
        },
    );
}
