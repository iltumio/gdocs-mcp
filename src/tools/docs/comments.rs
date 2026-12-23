use serde_json::{Value, json};

use crate::error::{ToolError, ToolResult};
use crate::google::docs::DocumentGetOptions;
use crate::mcp::{ToolContext, ToolRegistry};
use crate::types::document_id_prop;

pub fn register(registry: &mut ToolRegistry) {
    register_list_comments(registry);
    register_get_comment(registry);
    register_add_comment(registry);
    register_reply_to_comment(registry);
    register_resolve_comment(registry);
    register_delete_comment(registry);
}

fn req_str<'a>(args: &'a Value, key: &str) -> ToolResult<&'a str> {
    args.get(key)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ToolError::user(format!("Missing required string parameter: {key}")))
}

fn register_list_comments(registry: &mut ToolRegistry) {
    registry.add(
        "listComments",
        "Lists all comments in a document with their IDs, authors, status, and quoted text. Returns data needed to call getComment, replyToComment, resolveComment, or deleteComment.",
        json!({
            "type": "object",
            "properties": { "documentId": document_id_prop() },
            "required": ["documentId"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let resp = ctx
                .google()
                .drive()
                .comments_list(
                    &doc_id,
                    &[
                        ("fields", "comments(id,content,quotedFileContent,author,createdTime,modifiedTime,resolved,replies)".to_string()),
                        ("pageSize", "100".to_string()),
                    ],
                )
                .await?;
            let comments: Vec<Value> = resp
                .get("comments")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .map(|c| {
                            json!({
                                "id": c.get("id"),
                                "author": c.get("author").and_then(|a| a.get("displayName")).cloned().unwrap_or(Value::Null),
                                "content": c.get("content"),
                                "quotedText": c.get("quotedFileContent").and_then(|q| q.get("value")).cloned().unwrap_or(Value::Null),
                                "resolved": c.get("resolved").and_then(|v| v.as_bool()).unwrap_or(false),
                                "createdTime": c.get("createdTime"),
                                "modifiedTime": c.get("modifiedTime"),
                                "replyCount": c.get("replies").and_then(|r| r.as_array()).map(|a| a.len()).unwrap_or(0)
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            Ok(serde_json::to_string_pretty(&json!({ "comments": comments })).unwrap())
        },
    );
}

fn register_get_comment(registry: &mut ToolRegistry) {
    registry.add(
        "getComment",
        "Gets a specific comment and its full reply thread. Use listComments first to find the comment ID.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "commentId": { "type": "string", "description": "The ID of the comment to retrieve" }
            },
            "required": ["documentId", "commentId"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let comment_id = req_str(&args, "commentId")?.to_string();
            let c = ctx
                .google()
                .drive()
                .comments_get(
                    &doc_id,
                    &comment_id,
                    &[(
                        "fields",
                        "id,content,quotedFileContent,author,createdTime,resolved,replies(id,content,author,createdTime)".to_string(),
                    )],
                )
                .await?;
            let replies: Vec<Value> = c
                .get("replies")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .map(|r| {
                            json!({
                                "id": r.get("id"),
                                "author": r.get("author").and_then(|a| a.get("displayName")).cloned().unwrap_or(Value::Null),
                                "content": r.get("content"),
                                "createdTime": r.get("createdTime")
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();

            Ok(serde_json::to_string_pretty(&json!({
                "id": c.get("id"),
                "author": c.get("author").and_then(|a| a.get("displayName")).cloned().unwrap_or(Value::Null),
                "content": c.get("content"),
                "quotedText": c.get("quotedFileContent").and_then(|q| q.get("value")).cloned().unwrap_or(Value::Null),
                "resolved": c.get("resolved").and_then(|v| v.as_bool()).unwrap_or(false),
                "createdTime": c.get("createdTime"),
                "replies": replies
            }))
            .unwrap())
        },
    );
}

fn register_add_comment(registry: &mut ToolRegistry) {
    registry.add(
        "addComment",
        "Adds a comment to the document at the specified text range. Use listComments to retrieve the comment ID after creation.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "startIndex": { "type": "integer", "minimum": 1 },
                "endIndex": { "type": "integer", "minimum": 1 },
                "content": { "type": "string", "minLength": 1 }
            },
            "required": ["documentId", "startIndex", "endIndex", "content"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let start = args.get("startIndex").and_then(|v| v.as_i64()).ok_or_else(|| ToolError::user("Missing startIndex"))?;
            let end = args.get("endIndex").and_then(|v| v.as_i64()).ok_or_else(|| ToolError::user("Missing endIndex"))?;
            if start < 1 || end <= start {
                return Err(ToolError::user("endIndex must be greater than startIndex"));
            }
            let content = req_str(&args, "content")?.to_string();

            let doc = ctx.google().docs().get(&doc_id, DocumentGetOptions::default()).await?;
            let mut quoted_text = String::new();
            if let Some(elements) = doc.get("body").and_then(|b| b.get("content")).and_then(|c| c.as_array()) {
                for el in elements {
                    if let Some(pes) = el.get("paragraph").and_then(|p| p.get("elements")).and_then(|e| e.as_array()) {
                        for pe in pes {
                            if let Some(text) = pe.get("textRun").and_then(|tr| tr.get("content")).and_then(|v| v.as_str()) {
                                let es = pe.get("startIndex").and_then(|v| v.as_i64()).unwrap_or(0);
                                let ee = pe.get("endIndex").and_then(|v| v.as_i64()).unwrap_or(0);
                                if ee > start && es < end {
                                    let u16s: Vec<u16> = text.encode_utf16().collect();
                                    let s_off = (start - es).max(0) as usize;
                                    let e_off = ((end - es).max(0) as usize).min(u16s.len());
                                    if s_off < e_off {
                                        quoted_text.push_str(&String::from_utf16_lossy(&u16s[s_off..e_off]));
                                    }
                                }
                            }
                        }
                    }
                }
            }

            let anchor = json!({
                "r": doc_id,
                "a": [{
                    "txt": {
                        "o": start - 1,
                        "l": end - start,
                        "ml": end - start
                    }
                }]
            })
            .to_string();

            let resp = ctx
                .google()
                .drive()
                .comments_create(
                    &doc_id,
                    &[("fields", "id,content,quotedFileContent,author,createdTime,resolved".to_string())],
                    &json!({
                        "content": content,
                        "quotedFileContent": { "value": quoted_text, "mimeType": "text/html" },
                        "anchor": anchor
                    }),
                )
                .await?;
            let id = resp.get("id").and_then(|v| v.as_str()).unwrap_or("unknown");
            Ok(format!("Comment added successfully. Comment ID: {id}"))
        },
    );
}

fn register_reply_to_comment(registry: &mut ToolRegistry) {
    registry.add(
        "replyToComment",
        "Adds a reply to an existing comment thread. Use listComments or getComment to find the comment ID.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "commentId": { "type": "string" },
                "content": { "type": "string", "minLength": 1 }
            },
            "required": ["documentId", "commentId", "content"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let comment_id = req_str(&args, "commentId")?.to_string();
            let content = req_str(&args, "content")?.to_string();
            let resp = ctx
                .google()
                .drive()
                .replies_create(
                    &doc_id,
                    &comment_id,
                    &[("fields", "id,content,author,createdTime".to_string())],
                    &json!({ "content": content }),
                )
                .await?;
            let id = resp.get("id").and_then(|v| v.as_str()).unwrap_or("unknown");
            Ok(format!("Reply added successfully. Reply ID: {id}"))
        },
    );
}

fn register_resolve_comment(registry: &mut ToolRegistry) {
    registry.add(
        "resolveComment",
        "Marks a comment as resolved. Note: resolved status may not persist in the Google Docs UI due to a Drive API limitation.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "commentId": { "type": "string" }
            },
            "required": ["documentId", "commentId"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let comment_id = req_str(&args, "commentId")?.to_string();
            let drive = ctx.google().drive();
            let current = drive
                .comments_get(&doc_id, &comment_id, &[("fields", "content".to_string())])
                .await?;
            drive
                .comments_update(
                    &doc_id,
                    &comment_id,
                    &[("fields", "id,resolved".to_string())],
                    &json!({
                        "content": current.get("content"),
                        "resolved": true
                    }),
                )
                .await?;
            let verify = drive
                .comments_get(&doc_id, &comment_id, &[("fields", "resolved".to_string())])
                .await?;
            if verify.get("resolved").and_then(|v| v.as_bool()) == Some(true) {
                Ok(format!("Comment {comment_id} has been marked as resolved."))
            } else {
                Ok(format!(
                    "Attempted to resolve comment {comment_id}, but the resolved status may not persist in the Google Docs UI due to API limitations. The comment can be resolved manually in the Google Docs interface."
                ))
            }
        },
    );
}

fn register_delete_comment(registry: &mut ToolRegistry) {
    registry.add(
        "deleteComment",
        "Permanently deletes a comment and all its replies from the document.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop(),
                "commentId": { "type": "string" }
            },
            "required": ["documentId", "commentId"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let doc_id = req_str(&args, "documentId")?.to_string();
            let comment_id = req_str(&args, "commentId")?.to_string();
            ctx.google()
                .drive()
                .comments_delete(&doc_id, &comment_id)
                .await?;
            Ok(format!("Comment {comment_id} has been deleted."))
        },
    );
}
