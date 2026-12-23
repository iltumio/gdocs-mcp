use futures_util::future::try_join_all;
use serde_json::{Map, Value, json};

use crate::error::ToolError;
use crate::google::GoogleApiError;
use crate::mcp::{ToolContext, ToolRegistry};

use super::helpers::{
    ComposeError, DraftRequestArgs, attachments_parameter_schema, collect_attachments,
    copy_if_present, drafts_create_with_media, drafts_update_with_media, extract_message_body,
    find_header_value, get_user_profile, optional_int_range, optional_string,
    optional_string_array, payload_headers, prepare_mime_request, pretty_json,
    require_strict_object, require_string, require_to_recipients, to_parameter_schema,
};

pub fn register_draft_tools(registry: &mut ToolRegistry) {
    register_create_draft(registry);
    register_list_drafts(registry);
    register_get_draft(registry);
    register_update_draft(registry);
    register_send_draft(registry);
    register_delete_draft(registry);
}

fn register_create_draft(registry: &mut ToolRegistry) {
    registry.add(
        "createDraft",
        "Creates a Gmail draft (does NOT send). Use this for AI-composed emails that the user should review before sending. The draft appears in the Gmail Drafts folder and can be sent later with sendDraft, edited with updateDraft, or deleted with deleteDraft. Supports threading via replyToMessageId and local file attachments. The response includes the From address of the account the draft was created in.",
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
                    "description": "Plain-text body of the draft."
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
                    "description": "Optional Gmail message ID to draft a reply to. The draft is threaded with the original."
                },
                "attachments": attachments_parameter_schema()
            },
            "required": ["to", "subject", "body"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let obj = require_strict_object(
                &args,
                &[
                    "to",
                    "subject",
                    "body",
                    "cc",
                    "bcc",
                    "replyToMessageId",
                    "attachments",
                ],
            )?;
            let to = require_to_recipients(obj)?;
            let subject = require_string(obj, "subject")?;
            let body = require_string(obj, "body")?;
            let cc = optional_string_array(obj, "cc")?;
            let bcc = optional_string_array(obj, "bcc")?;
            let reply_to_message_id = optional_string(obj, "replyToMessageId")?;
            let attachments = optional_string_array(obj, "attachments")?;

            let gmail = ctx.google().gmail();

            let draft_args = DraftRequestArgs {
                to,
                subject: subject.clone(),
                body,
                cc,
                bcc,
                reply_to_message_id: reply_to_message_id.clone(),
                draft_id: None,
                attachments,
            };

            let map_create_err = |err: GoogleApiError| {
                tracing::error!("Error creating draft: {}", err.message);
                match err.status {
                    Some(401) => ToolError::user(
                        "Gmail authorization failed. Re-authorize to grant the gmail.modify scope.",
                    ),
                    Some(403) => ToolError::user(
                        "Permission denied. Confirm the gmail.modify scope was granted.",
                    ),
                    Some(400) => ToolError::user(format!("Gmail rejected the draft: {}", err.message)),
                    _ => ToolError::user(format!("Failed to create draft: {}", err.message)),
                }
            };

            let prepared = prepare_mime_request(&gmail, &draft_args, ctx.is_remote)
                .await
                .map_err(|e| match e {
                    ComposeError::Attachment(te) => {
                        tracing::error!("Error creating draft: {te}");
                        ToolError::user(format!("Failed to create draft: {te}"))
                    }
                    ComposeError::Api(err) => map_create_err(err),
                })?;

            tracing::info!(
                "Creating Gmail draft to {}{}",
                prepared.to_list.join(", "),
                reply_to_message_id
                    .as_deref()
                    .map(|id| format!(" (reply to {id})"))
                    .unwrap_or_default()
            );
            for att in &prepared.attachments {
                tracing::info!("Attaching {} ({} bytes)", att.filename, att.size);
            }

            let create_fut = async {
                if let Some(ref mime) = prepared.media_rfc822 {
                    drafts_create_with_media(&gmail, &prepared.message, mime).await
                } else {
                    gmail
                        .drafts_create(&json!({ "message": prepared.message }))
                        .await
                }
            };
            // Only reports which mailbox the draft landed in; failing it must not
            // turn a created draft into an error the caller would retry.
            let profile_fut = async { get_user_profile(&gmail).await.ok() };

            let (create_res, profile) = tokio::join!(create_fut, profile_fut);
            let response = create_res.map_err(map_create_err)?;

            let draft_id_val = response.get("id").cloned();
            let draft_id_str = draft_id_val
                .as_ref()
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let from_addr = profile
                .as_ref()
                .and_then(|p| p.get("emailAddress"))
                .and_then(Value::as_str)
                .map(|s| Value::String(s.to_string()))
                .unwrap_or(Value::Null);

            let mut out = Map::new();
            out.insert("success".to_string(), Value::Bool(true));
            if let Some(did) = draft_id_val {
                out.insert("draftId".to_string(), did);
            }
            if let Some(mid) = response.get("message").and_then(|m| m.get("id")) {
                out.insert("messageId".to_string(), mid.clone());
            }
            if let Some(tid) = response.get("message").and_then(|m| m.get("threadId")) {
                out.insert("threadId".to_string(), tid.clone());
            }
            out.insert("from".to_string(), from_addr);
            out.insert("to".to_string(), json!(prepared.to_list));
            out.insert("subject".to_string(), Value::String(subject));
            out.insert(
                "attachments".to_string(),
                serde_json::to_value(&prepared.attachments)
                    .unwrap_or_else(|_| Value::Array(Vec::new())),
            );
            out.insert(
                "message".to_string(),
                Value::String(format!(
                    "Draft created. Use sendDraft with draftId=\"{draft_id_str}\" to send it, or updateDraft to edit it first."
                )),
            );

            pretty_json(&Value::Object(out))
        },
    );
}

fn register_list_drafts(registry: &mut ToolRegistry) {
    registry.add(
        "listDrafts",
        "Lists Gmail drafts for the authenticated user. Returns draft IDs along with the recipient, subject, snippet, and date for each. Use sendDraft, updateDraft, or deleteDraft to act on a returned draft.",
        json!({
            "type": "object",
            "properties": {
                "maxResults": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 100,
                    "default": 25,
                    "description": "Maximum number of drafts to return (1-100). Defaults to 25."
                },
                "q": {
                    "type": "string",
                    "description": "Optional Gmail search query to filter drafts (e.g. \"subject:proposal\")."
                }
            },
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let obj = require_strict_object(&args, &["maxResults", "q"])?;
            let max_results = optional_int_range(obj, "maxResults", 1, 100, 25)?;
            let q = optional_string(obj, "q")?;

            let gmail = ctx.google().gmail();
            tracing::info!("Listing Gmail drafts (max={})", max_results);

            let mut query = vec![("maxResults", max_results.to_string())];
            if let Some(ref q_val) = q {
                query.push(("q", q_val.clone()));
            }

            let map_list_err = |err: GoogleApiError| {
                tracing::error!("Error listing drafts: {}", err.message);
                match err.status {
                    Some(403) => ToolError::user(
                        "Permission denied. Confirm the gmail.modify scope was granted.",
                    ),
                    _ => ToolError::user(format!("Failed to list drafts: {}", err.message)),
                }
            };

            let list_response = gmail.drafts_list(&query).await.map_err(map_list_err)?;
            let draft_refs = list_response
                .get("drafts")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();

            if draft_refs.is_empty() {
                return pretty_json(&json!({
                    "drafts": [],
                    "resultSizeEstimate": list_response.get("resultSizeEstimate").and_then(Value::as_u64).unwrap_or(0),
                    "nextPageToken": list_response.get("nextPageToken").cloned().unwrap_or(Value::Null),
                }));
            }

            let detail_futs = draft_refs.iter().map(|dref| {
                let gmail_ref = gmail.clone();
                let id = dref
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                async move {
                    gmail_ref
                        .drafts_get(&id, &[("format", "metadata".to_string())])
                        .await
                }
            });

            let detailed = try_join_all(detail_futs).await.map_err(map_list_err)?;

            let drafts: Vec<Value> = detailed
                .iter()
                .map(|draft| {
                    let msg = draft.get("message");
                    let headers = msg.and_then(payload_headers);
                    let mut entry = Map::new();
                    if let Some(did) = draft.get("id") {
                        entry.insert("draftId".to_string(), did.clone());
                    }
                    if let Some(mid) = msg.and_then(|m| m.get("id")) {
                        entry.insert("messageId".to_string(), mid.clone());
                    }
                    if let Some(tid) = msg.and_then(|m| m.get("threadId")) {
                        entry.insert("threadId".to_string(), tid.clone());
                    }
                    entry.insert(
                        "snippet".to_string(),
                        Value::String(
                            msg.and_then(|m| m.get("snippet"))
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                        ),
                    );
                    entry.insert(
                        "to".to_string(),
                        find_header_value(headers, "To")
                            .map(Value::String)
                            .unwrap_or(Value::Null),
                    );
                    entry.insert(
                        "cc".to_string(),
                        find_header_value(headers, "Cc")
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
                .unwrap_or(drafts.len() as u64);

            pretty_json(&json!({
                "drafts": drafts,
                "resultSizeEstimate": result_size_estimate,
                "nextPageToken": list_response.get("nextPageToken").cloned().unwrap_or(Value::Null),
            }))
        },
    );
}

fn register_get_draft(registry: &mut ToolRegistry) {
    registry.add(
        "getDraft",
        "Fetches a single Gmail draft by ID with full headers, body, and a list of attachments (metadata only). Use listDrafts to discover draft IDs.",
        json!({
            "type": "object",
            "properties": {
                "draftId": {
                    "type": "string",
                    "description": "The Gmail draft ID, typically from listDrafts results."
                }
            },
            "required": ["draftId"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let obj = require_strict_object(&args, &["draftId"])?;
            let draft_id = require_string(obj, "draftId")?;

            let gmail = ctx.google().gmail();
            tracing::info!("Getting Gmail draft {}", draft_id);

            let draft = gmail
                .drafts_get(&draft_id, &[("format", "full".to_string())])
                .await
                .map_err(|err| {
                    tracing::error!("Error getting draft: {}", err.message);
                    match err.status {
                        Some(404) => ToolError::user(format!("Draft not found (ID: {draft_id}).")),
                        Some(403) => ToolError::user(
                            "Permission denied. Confirm the gmail.modify scope was granted.",
                        ),
                        _ => ToolError::user(format!("Failed to get draft: {}", err.message)),
                    }
                })?;

            let msg = draft.get("message");
            let payload = msg.and_then(|m| m.get("payload"));
            let headers = msg.and_then(payload_headers);
            let body = extract_message_body(payload);
            let attachments = collect_attachments(payload);

            let mut out = Map::new();
            if let Some(did) = draft.get("id") {
                out.insert("draftId".to_string(), did.clone());
            }
            if let Some(mid) = msg.and_then(|m| m.get("id")) {
                out.insert("messageId".to_string(), mid.clone());
            }
            if let Some(tid) = msg.and_then(|m| m.get("threadId")) {
                out.insert("threadId".to_string(), tid.clone());
            }
            out.insert(
                "labelIds".to_string(),
                msg.and_then(|m| m.get("labelIds"))
                    .cloned()
                    .unwrap_or_else(|| Value::Array(Vec::new())),
            );
            out.insert(
                "snippet".to_string(),
                Value::String(
                    msg.and_then(|m| m.get("snippet"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                ),
            );
            out.insert(
                "headers".to_string(),
                json!({
                    "from": find_header_value(headers, "From"),
                    "to": find_header_value(headers, "To"),
                    "cc": find_header_value(headers, "Cc"),
                    "bcc": find_header_value(headers, "Bcc"),
                    "subject": find_header_value(headers, "Subject"),
                    "date": find_header_value(headers, "Date"),
                }),
            );
            out.insert(
                "body".to_string(),
                json!({ "text": body.text, "html": body.html }),
            );
            out.insert(
                "attachments".to_string(),
                serde_json::to_value(&attachments).unwrap_or_else(|_| Value::Array(Vec::new())),
            );

            pretty_json(&Value::Object(out))
        },
    );
}

fn register_update_draft(registry: &mut ToolRegistry) {
    registry.add(
        "updateDraft",
        "Replaces the contents of an existing Gmail draft. The new contents fully overwrite the old draft (this is a full replace, not a patch), attachments included: pass attachments again or the draft loses them. The draft stays in its thread unless replyToMessageId names another message. Use this when iterating on an AI-composed draft before sending.",
        json!({
            "type": "object",
            "properties": {
                "draftId": {
                    "type": "string",
                    "description": "The Gmail draft ID to update."
                },
                "to": to_parameter_schema(),
                "subject": {
                    "type": "string",
                    "description": "Email subject line."
                },
                "body": {
                    "type": "string",
                    "description": "New plain-text body of the draft."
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
                    "description": "Optional Gmail message ID to thread the draft with."
                },
                "attachments": attachments_parameter_schema()
            },
            "required": ["draftId", "to", "subject", "body"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let obj = require_strict_object(
                &args,
                &[
                    "draftId",
                    "to",
                    "subject",
                    "body",
                    "cc",
                    "bcc",
                    "replyToMessageId",
                    "attachments",
                ],
            )?;
            let draft_id = require_string(obj, "draftId")?;
            let to = require_to_recipients(obj)?;
            let subject = require_string(obj, "subject")?;
            let body = require_string(obj, "body")?;
            let cc = optional_string_array(obj, "cc")?;
            let bcc = optional_string_array(obj, "bcc")?;
            let reply_to_message_id = optional_string(obj, "replyToMessageId")?;
            let attachments = optional_string_array(obj, "attachments")?;

            let gmail = ctx.google().gmail();
            tracing::info!("Updating Gmail draft {}", draft_id);

            let draft_args = DraftRequestArgs {
                to,
                subject: subject.clone(),
                body,
                cc,
                bcc,
                reply_to_message_id,
                draft_id: Some(draft_id.clone()),
                attachments,
            };

            let map_update_err = |err: GoogleApiError| {
                tracing::error!("Error updating draft: {}", err.message);
                match err.status {
                    Some(404) => ToolError::user(format!("Draft not found (ID: {draft_id}).")),
                    Some(403) => ToolError::user(
                        "Permission denied. Confirm the gmail.modify scope was granted.",
                    ),
                    Some(400) => {
                        ToolError::user(format!("Gmail rejected the draft update: {}", err.message))
                    }
                    _ => ToolError::user(format!("Failed to update draft: {}", err.message)),
                }
            };

            let prepared = prepare_mime_request(&gmail, &draft_args, ctx.is_remote)
                .await
                .map_err(|e| match e {
                    ComposeError::Attachment(te) => {
                        tracing::error!("Error updating draft: {te}");
                        ToolError::user(format!("Failed to update draft: {te}"))
                    }
                    ComposeError::Api(err) => map_update_err(err),
                })?;

            for att in &prepared.attachments {
                tracing::info!("Attaching {} ({} bytes)", att.filename, att.size);
            }

            let response = if let Some(ref mime) = prepared.media_rfc822 {
                drafts_update_with_media(&gmail, &draft_id, &prepared.message, mime).await
            } else {
                gmail
                    .drafts_update(&draft_id, &json!({ "message": prepared.message }))
                    .await
            }
            .map_err(map_update_err)?;

            let mut out = Map::new();
            out.insert("success".to_string(), Value::Bool(true));
            if let Some(did) = response.get("id") {
                out.insert("draftId".to_string(), did.clone());
            }
            if let Some(mid) = response.get("message").and_then(|m| m.get("id")) {
                out.insert("messageId".to_string(), mid.clone());
            }
            if let Some(tid) = response.get("message").and_then(|m| m.get("threadId")) {
                out.insert("threadId".to_string(), tid.clone());
            }
            out.insert("to".to_string(), json!(prepared.to_list));
            out.insert("subject".to_string(), Value::String(subject));
            out.insert(
                "attachments".to_string(),
                serde_json::to_value(&prepared.attachments)
                    .unwrap_or_else(|_| Value::Array(Vec::new())),
            );
            out.insert(
                "message".to_string(),
                Value::String(format!("Draft {draft_id} updated.")),
            );

            pretty_json(&Value::Object(out))
        },
    );
}

fn register_send_draft(registry: &mut ToolRegistry) {
    registry.add(
        "sendDraft",
        "Sends an existing Gmail draft. After sending, the draft is removed and the message appears in Sent. This is the second half of the compose-review-send flow that pairs with createDraft.",
        json!({
            "type": "object",
            "properties": {
                "draftId": {
                    "type": "string",
                    "description": "The Gmail draft ID to send (from createDraft or listDrafts)."
                }
            },
            "required": ["draftId"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let obj = require_strict_object(&args, &["draftId"])?;
            let draft_id = require_string(obj, "draftId")?;

            let gmail = ctx.google().gmail();
            tracing::info!("Sending Gmail draft {}", draft_id);

            let response = gmail
                .drafts_send(&json!({ "id": draft_id }))
                .await
                .map_err(|err| {
                    tracing::error!("Error sending draft: {}", err.message);
                    match err.status {
                        Some(404) => ToolError::user(format!("Draft not found (ID: {draft_id}).")),
                        Some(403) => ToolError::user(
                            "Permission denied. The account does not have permission to send mail via this OAuth client.",
                        ),
                        Some(400) => ToolError::user(format!(
                            "Gmail rejected the send: {}. Verify the draft has at least one recipient and a subject.",
                            err.message
                        )),
                        _ => ToolError::user(format!("Failed to send draft: {}", err.message)),
                    }
                })?;

            let sent_id = response
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("");

            let mut out = Map::new();
            out.insert("success".to_string(), Value::Bool(true));
            out.insert("draftId".to_string(), Value::String(draft_id.clone()));
            if let Some(mid) = response.get("id") {
                out.insert("messageId".to_string(), mid.clone());
            }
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
                Value::String(format!("Draft {draft_id} sent. Message ID: {sent_id}.")),
            );

            pretty_json(&Value::Object(out))
        },
    );
}

fn register_delete_draft(registry: &mut ToolRegistry) {
    registry.add(
        "deleteDraft",
        "Permanently deletes a Gmail draft. This is irreversible — the draft is removed entirely, not moved to Trash. Use when an AI-composed draft was rejected or replaced.",
        json!({
            "type": "object",
            "properties": {
                "draftId": {
                    "type": "string",
                    "description": "The Gmail draft ID to delete (from createDraft or listDrafts)."
                }
            },
            "required": ["draftId"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let obj = require_strict_object(&args, &["draftId"])?;
            let draft_id = require_string(obj, "draftId")?;

            let gmail = ctx.google().gmail();
            tracing::info!("Deleting Gmail draft {}", draft_id);

            gmail.drafts_delete(&draft_id).await.map_err(|err| {
                tracing::error!("Error deleting draft: {}", err.message);
                match err.status {
                    Some(404) => ToolError::user(format!("Draft not found (ID: {draft_id}).")),
                    Some(403) => ToolError::user(
                        "Permission denied. Confirm the gmail.modify scope was granted.",
                    ),
                    _ => ToolError::user(format!("Failed to delete draft: {}", err.message)),
                }
            })?;

            pretty_json(&json!({
                "success": true,
                "draftId": draft_id,
                "message": format!("Draft {draft_id} permanently deleted."),
            }))
        },
    );
}
