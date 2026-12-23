use serde_json::{Map, Value, json};

use crate::error::ToolError;
use crate::mcp::{ToolContext, ToolRegistry};

use super::{insert_if_present, opt_bool, opt_str, pretty_json, req_non_empty_str, req_str};

pub const MARKDOWN_MIME: &str = "text/markdown";

/// Ensures a Drive file name ends in `.md` (or `.markdown`).
pub fn ensure_markdown_file_name(name: &str) -> String {
    let trimmed = name.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.ends_with(".md") || lower.ends_with(".markdown") {
        trimmed.to_string()
    } else {
        format!("{trimmed}.md")
    }
}

/// True when a Drive MIME type holds raw editable text (not a Google Workspace doc).
pub fn is_editable_markdown_mime(mime: &str) -> bool {
    matches!(mime, "text/markdown" | "text/x-markdown" | "text/plain") || mime.starts_with("text/")
}

/// Truncates content to `max_length` characters, reporting whether it was cut.
pub fn truncate_content(content: &str, max_length: usize) -> (String, bool) {
    let mut chars = content.chars();
    let truncated_str: String = chars.by_ref().take(max_length).collect();
    let was_truncated = chars.next().is_some();
    (truncated_str, was_truncated)
}

pub fn register_markdown_file_tools(registry: &mut ToolRegistry) {
    register_create_markdown_file(registry);
    register_read_markdown_file(registry);
    register_update_markdown_file(registry);
}

fn register_create_markdown_file(registry: &mut ToolRegistry) {
    registry.add(
        "createMarkdownFile",
        "Creates a native Markdown (.md) file in Google Drive. Unlike createDocument (which makes a Google Doc and converts markdown to formatted content), this keeps the raw .md source so Docs/Drive edit it natively with live preview and comments preserved.",
        json!({
            "type": "object",
            "properties": {
                "title": {
                    "type": "string",
                    "minLength": 1,
                    "description": "Title for the new file. The .md extension is added if missing."
                },
                "parentFolderId": {
                    "type": "string",
                    "description": "ID of folder where the file should be created. If not provided, creates in Drive root."
                },
                "content": {
                    "type": "string",
                    "description": "Raw markdown source to store. If omitted, creates an empty .md file."
                }
            },
            "required": ["title"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let title = req_non_empty_str(&args, "title")?.to_string();
            let parent_folder_id = opt_str(&args, "parentFolderId")
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let content = opt_str(&args, "content").map(ToString::to_string);

            tracing::info!("Creating native markdown file \"{title}\"");

            let mut metadata = json!({
                "name": ensure_markdown_file_name(&title),
                "mimeType": MARKDOWN_MIME,
            });
            if let Some(ref pid) = parent_folder_id {
                metadata["parents"] = json!([pid]);
            }

            let params = [
                ("fields", "id,name,mimeType,webViewLink".to_string()),
                ("supportsAllDrives", "true".to_string()),
            ];

            let drive = ctx.google().drive();
            let res = if let Some(ref body) = content {
                drive
                    .files_create_multipart(&params, &metadata, MARKDOWN_MIME, body.as_bytes())
                    .await
            } else {
                drive.files_create(&params, &metadata).await
            };

            let file = res.map_err(|e| {
                tracing::error!("Error creating markdown file: {}", e.message);
                if e.status == Some(404) {
                    ToolError::user("Parent folder not found. Check the folder ID.")
                } else if e.status == Some(403) {
                    ToolError::user(
                        "Permission denied. Make sure you have write access to the destination folder.",
                    )
                } else {
                    ToolError::user(format!("Failed to create markdown file: {}", e.message))
                }
            })?;

            let mut out = Map::new();
            insert_if_present(&mut out, "id", file.get("id"));
            insert_if_present(&mut out, "name", file.get("name"));
            insert_if_present(&mut out, "mimeType", file.get("mimeType"));
            insert_if_present(&mut out, "url", file.get("webViewLink"));
            pretty_json(&Value::Object(out))
        },
    );
}

fn register_read_markdown_file(registry: &mut ToolRegistry) {
    registry.add(
        "readMarkdownFile",
        "Reads the raw markdown source of a native .md file in Drive (mimeType text/markdown). For Google Docs documents, use readDocument instead.",
        json!({
            "type": "object",
            "properties": {
                "fileId": {
                    "type": "string",
                    "description": "The Drive file ID of the .md file."
                },
                "maxLength": {
                    "type": "integer",
                    "minimum": 1,
                    "default": 100000,
                    "description": "Maximum characters to return. Longer files are truncated."
                }
            },
            "required": ["fileId"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let file_id = req_str(&args, "fileId")?.to_string();
            let max_length: usize = match args.get("maxLength") {
                None | Some(Value::Null) => 100_000,
                Some(v) => {
                    let n = v.as_i64().ok_or_else(|| {
                        ToolError::user("Parameter 'maxLength' must be a positive integer.")
                    })?;
                    if n <= 0 {
                        return Err(ToolError::user(
                            "Parameter 'maxLength' must be a positive integer.",
                        ));
                    }
                    usize::try_from(n).unwrap_or(usize::MAX)
                }
            };

            tracing::info!("Reading markdown file {file_id}");

            let drive = ctx.google().drive();
            let map_err = |e: crate::google::GoogleApiError| {
                tracing::error!("Error reading markdown file: {}", e.message);
                if e.status == Some(404) {
                    ToolError::user("File not found. Check the file ID.")
                } else {
                    ToolError::user(format!("Failed to read markdown file: {}", e.message))
                }
            };

            let meta = drive
                .files_get(
                    &file_id,
                    &[
                        ("fields", "id,name,mimeType,size".to_string()),
                        ("supportsAllDrives", "true".to_string()),
                    ],
                )
                .await
                .map_err(map_err)?;

            let mime_type = meta
                .get("mimeType")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("application/octet-stream");

            if mime_type.starts_with("application/vnd.google-apps.") {
                return Err(ToolError::user(format!(
                    "File is a Google Workspace document ({mime_type}), not a native .md file. Use readDocument with this ID instead."
                )));
            }
            if !is_editable_markdown_mime(mime_type) {
                return Err(ToolError::user(format!(
                    "File MIME type {mime_type} is not editable text. readMarkdownFile supports text files such as text/markdown."
                )));
            }

            let (bytes, _) = drive
                .files_get_media(&file_id, true)
                .await
                .map_err(map_err)?;
            let raw = String::from_utf8_lossy(&bytes);
            let (content, truncated) = truncate_content(&raw, max_length);

            let mut out = Map::new();
            insert_if_present(&mut out, "id", meta.get("id"));
            insert_if_present(&mut out, "name", meta.get("name"));
            out.insert("mimeType".to_string(), Value::String(mime_type.to_string()));
            insert_if_present(&mut out, "size", meta.get("size"));
            out.insert("truncated".to_string(), Value::Bool(truncated));
            out.insert("content".to_string(), Value::String(content));
            pretty_json(&Value::Object(out))
        },
    );
}

fn register_update_markdown_file(registry: &mut ToolRegistry) {
    registry.add(
        "updateMarkdownFile",
        "Replaces (or appends to) the raw markdown source of a native .md file in Drive. Edits apply as file content, not as Docs suggestions: use listSuggestions/manageSuggestions only for Google Docs.",
        json!({
            "type": "object",
            "properties": {
                "fileId": {
                    "type": "string",
                    "description": "The Drive file ID of the .md file."
                },
                "content": {
                    "type": "string",
                    "description": "Markdown source to write. With append=true it is added after the current content."
                },
                "append": {
                    "type": "boolean",
                    "default": false,
                    "description": "When true, appends content to the file instead of replacing it."
                }
            },
            "required": ["fileId", "content"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let file_id = req_str(&args, "fileId")?.to_string();
            let content = req_str(&args, "content")?.to_string();
            let append = opt_bool(&args, "append", false);

            tracing::info!(
                "Updating markdown file {file_id}{}",
                if append { " (append)" } else { "" }
            );

            let drive = ctx.google().drive();
            let map_err = |e: crate::google::GoogleApiError| {
                tracing::error!("Error updating markdown file: {}", e.message);
                if e.status == Some(404) {
                    ToolError::user("File not found. Check the file ID.")
                } else {
                    ToolError::user(format!("Failed to update markdown file: {}", e.message))
                }
            };

            let meta = drive
                .files_get(
                    &file_id,
                    &[
                        ("fields", "id,name,mimeType".to_string()),
                        ("supportsAllDrives", "true".to_string()),
                    ],
                )
                .await
                .map_err(map_err)?;

            let mime_type = meta
                .get("mimeType")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("application/octet-stream");

            if mime_type.starts_with("application/vnd.google-apps.") {
                return Err(ToolError::user(format!(
                    "File is a Google Workspace document ({mime_type}). Edit it with the Docs tools (modifyText, replaceRangeWithMarkdown) instead."
                )));
            }
            if !is_editable_markdown_mime(mime_type) {
                return Err(ToolError::user(format!(
                    "File MIME type {mime_type} is not editable text."
                )));
            }

            let next = if append {
                let (current_bytes, _) = drive
                    .files_get_media(&file_id, true)
                    .await
                    .map_err(map_err)?;
                let mut combined = String::from_utf8_lossy(&current_bytes).into_owned();
                combined.push_str(&content);
                combined
            } else {
                content
            };

            // Keep the file's existing media type so uploading doesn't silently convert .txt/.csv files.
            let updated = drive
                .files_update_media(
                    &file_id,
                    &[
                        (
                            "fields",
                            "id,name,mimeType,webViewLink,modifiedTime".to_string(),
                        ),
                        ("supportsAllDrives", "true".to_string()),
                    ],
                    mime_type,
                    next.as_bytes(),
                )
                .await
                .map_err(map_err)?;

            let mut out = Map::new();
            insert_if_present(&mut out, "id", updated.get("id"));
            insert_if_present(&mut out, "name", updated.get("name"));
            insert_if_present(&mut out, "mimeType", updated.get("mimeType"));
            insert_if_present(&mut out, "url", updated.get("webViewLink"));
            insert_if_present(&mut out, "modifiedTime", updated.get("modifiedTime"));
            pretty_json(&Value::Object(out))
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ensure_markdown_name_cases() {
        assert_eq!(ensure_markdown_file_name("notes"), "notes.md");
        assert_eq!(ensure_markdown_file_name("notes.md"), "notes.md");
        assert_eq!(ensure_markdown_file_name("notes.MD"), "notes.MD");
        assert_eq!(
            ensure_markdown_file_name("notes.markdown"),
            "notes.markdown"
        );
        assert_eq!(ensure_markdown_file_name("  notes  "), "notes.md");
    }

    #[test]
    fn editable_markdown_mime_cases() {
        assert!(is_editable_markdown_mime("text/markdown"));
        assert!(is_editable_markdown_mime("text/x-markdown"));
        assert!(is_editable_markdown_mime("text/plain"));
        assert!(is_editable_markdown_mime("text/csv"));
        assert!(!is_editable_markdown_mime(
            "application/vnd.google-apps.document"
        ));
        assert!(!is_editable_markdown_mime("application/pdf"));
        assert!(!is_editable_markdown_mime("image/png"));
    }

    #[test]
    fn truncate_content_cases() {
        assert_eq!(truncate_content("abc", 10), ("abc".to_string(), false));
        assert_eq!(truncate_content("abcdef", 4), ("abcd".to_string(), true));
    }
}
