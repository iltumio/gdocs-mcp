use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use futures_util::StreamExt;
use serde_json::{Map, Value, json};
use tokio::io::AsyncWriteExt;

use crate::error::ToolError;
use crate::mcp::download_proxy::DownloadTokenInput;
use crate::mcp::{ToolContext, ToolRegistry};

use super::save_path_guard::{
    ensure_within_download_roots, parse_download_roots, resolve_against, unsafe_segment_below_root,
};
use super::{opt_bool, opt_enum, opt_str, pretty_json, req_str};

const MAX_TEXT_EXTRACT_CHARS: usize = 50_000;
const MAX_INLINE_BYTES: usize = 100 * 1024 * 1024;

pub fn workspace_export_default(mime_type: &str) -> Option<&'static str> {
    match mime_type {
        "application/vnd.google-apps.document" => Some("text/markdown"),
        "application/vnd.google-apps.spreadsheet" => Some("text/csv"),
        "application/vnd.google-apps.presentation" => Some("text/plain"),
        "application/vnd.google-apps.drawing" => Some("image/png"),
        "application/vnd.google-apps.script" => Some("application/vnd.google-apps.script+json"),
        _ => None,
    }
}

pub fn export_mime_to_extension(mime_type: &str) -> Option<&'static str> {
    match mime_type {
        "text/markdown" => Some(".md"),
        "text/plain" => Some(".txt"),
        "text/csv" => Some(".csv"),
        "text/tab-separated-values" => Some(".tsv"),
        "application/pdf" => Some(".pdf"),
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => Some(".docx"),
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => Some(".xlsx"),
        "application/vnd.openxmlformats-officedocument.presentationml.presentation" => {
            Some(".pptx")
        }
        "image/png" => Some(".png"),
        "image/jpeg" => Some(".jpg"),
        "application/vnd.google-apps.script+json" => Some(".json"),
        _ => None,
    }
}

pub fn is_text_mime_type(mime: &str) -> bool {
    mime.starts_with("text/")
        || mime == "application/json"
        || mime == "application/vnd.google-apps.script+json"
}

fn is_workspace_mime_type(mime: &str) -> bool {
    mime.starts_with("application/vnd.google-apps.")
}

fn basename_from_drive_name(raw: Option<&str>) -> String {
    let raw = raw.filter(|s| !s.is_empty()).unwrap_or("download");
    Path::new(raw)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("download")
        .to_string()
}

fn exported_filename(file_name: &str, export_mime: &str) -> String {
    let stem = Path::new(file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(file_name);
    let ext = export_mime_to_extension(export_mime).unwrap_or("");
    format!("{stem}{ext}")
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

pub fn register_download_file(registry: &mut ToolRegistry) {
    registry.add(
        "downloadFile",
        "Downloads any file from Google Drive to a local path. For Google Workspace files (Docs, Sheets, Slides), exports to a specified format (defaults to text/markdown for Docs, text/csv for Sheets). For regular files (PDFs, images, etc.), downloads the raw bytes. Optionally extracts and returns text content for text-based files.",
        json!({
            "type": "object",
            "properties": {
                "fileId": {
                    "type": "string",
                    "description": "The file ID from a Google Drive URL or previous tool result."
                },
                "savePath": {
                    "type": "string",
                    "description": "Local file path to save the downloaded file to. Parent directories are created automatically. If omitted, saves to the current working directory using the file's original name (with an appropriate extension for exported Google Workspace files)."
                },
                "exportMimeType": {
                    "type": "string",
                    "description": "For Google Workspace files only: the MIME type to export as. E.g. \"text/markdown\", \"application/pdf\", \"text/csv\". Defaults: Docs->text/markdown, Sheets->text/csv, Slides->text/plain, Drawings->image/png."
                },
                "extractText": {
                    "type": "boolean",
                    "default": true,
                    "description": "If true, return text content in the response (up to 50KB) alongside saving the file. Works for text/*, application/json. For binary files, only the save path is returned."
                },
                "returnAs": {
                    "type": "string",
                    "enum": ["url", "content"],
                    "default": "url",
                    "description": "Remote mode only. \"url\" (default): returns a short-lived download URL -- use curl -o to save to disk. \"content\": returns file content inline (text, image, or base64 resource)."
                }
            },
            "required": ["fileId"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let file_id = req_str(&args, "fileId")?.to_string();
            let save_path_arg = opt_str(&args, "savePath")
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let export_mime_arg = opt_str(&args, "exportMimeType")
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let extract_text = opt_bool(&args, "extractText", true);
            let return_as = opt_enum(&args, "returnAs", "url", &["url", "content"])?.to_string();

            tracing::info!(
                "Downloading file {file_id}{}",
                save_path_arg
                    .as_deref()
                    .map(|p| format!(" to {p}"))
                    .unwrap_or_default()
            );

            let drive = ctx.google().drive();
            let map_drive_err = |e: crate::google::GoogleApiError| {
                tracing::error!("Error downloading file {file_id}: {}", e.message);
                if e.status == Some(404) {
                    ToolError::user(format!(
                        "File not found (ID: {file_id}). Check the file ID."
                    ))
                } else if e.status == Some(403) {
                    ToolError::user(format!(
                        "Permission denied for file {file_id}. Ensure the authenticated user has access."
                    ))
                } else {
                    ToolError::user(format!("Failed to download file: {}", e.message))
                }
            };

            // 1. Get file metadata
            let metadata = drive
                .files_get(
                    &file_id,
                    &[
                        ("fields", "name,mimeType,size".to_string()),
                        ("supportsAllDrives", "true".to_string()),
                    ],
                )
                .await
                .map_err(map_drive_err)?;

            let file_name = basename_from_drive_name(metadata.get("name").and_then(|v| v.as_str()));
            let original_mime_type = metadata
                .get("mimeType")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("application/octet-stream")
                .to_string();
            let is_workspace = is_workspace_mime_type(&original_mime_type);

            // 2. Resolve export MIME type for Workspace files
            let export_mime: Option<String> = if is_workspace {
                match export_mime_arg
                    .clone()
                    .or_else(|| workspace_export_default(&original_mime_type).map(ToString::to_string))
                {
                    Some(mime) => Some(mime),
                    None => {
                        let short_type = original_mime_type
                            .trim_start_matches("application/vnd.google-apps.");
                        return Err(ToolError::user(format!(
                            "Unsupported Google Workspace type \"{short_type}\". Provide an exportMimeType parameter to specify the desired export format."
                        )));
                    }
                }
            } else {
                None
            };

            let output_mime = export_mime
                .as_deref()
                .unwrap_or(&original_mime_type)
                .to_string();

            // ---------- Remote mode ----------
            if ctx.is_remote {
                let resolved_file_name = match (&export_mime, is_workspace) {
                    (Some(em), true) => exported_filename(&file_name, em),
                    _ => file_name.clone(),
                };

                if return_as != "content" {
                    let access_token = ctx
                        .google()
                        .access_token()
                        .await
                        .map_err(|e| ToolError::user(format!("Request context missing: {}", e.message)))?;

                    let token = ctx.download_proxy.create_download_token(DownloadTokenInput {
                        file_id: file_id.clone(),
                        access_token,
                        export_mime: export_mime.clone(),
                        file_name: resolved_file_name.clone(),
                        mime_type: output_mime.clone(),
                        is_workspace,
                    });

                    let base = ctx
                        .base_url
                        .as_deref()
                        .unwrap_or("")
                        .trim_end_matches('/');
                    let download_url = format!("{base}/download/{token}");

                    let mut result = Map::new();
                    result.insert("downloadUrl".to_string(), Value::String(download_url));
                    result.insert("fileName".to_string(), Value::String(resolved_file_name));
                    result.insert(
                        "originalMimeType".to_string(),
                        Value::String(original_mime_type.clone()),
                    );
                    if is_workspace
                        && let Some(ref em) = export_mime
                    {
                        result.insert("exportedAs".to_string(), Value::String(em.clone()));
                    }

                    if extract_text && is_text_mime_type(&output_mime) {
                        let text_res = if is_workspace
                            && let Some(ref em) = export_mime
                        {
                            drive.files_export(&file_id, em).await
                        } else {
                            drive.files_get_media(&file_id, true).await
                        };
                        match text_res {
                            Ok((bytes, _)) => {
                                let raw = String::from_utf8_lossy(&bytes);
                                result.insert(
                                    "textContent".to_string(),
                                    Value::String(truncate_chars(&raw, MAX_TEXT_EXTRACT_CHARS)),
                                );
                            }
                            Err(_) => {
                                tracing::warn!("Could not extract text content");
                            }
                        }
                    }

                    return pretty_json(&Value::Object(result));
                }

                // returnAs == "content"
                let (file_bytes, _) = if is_workspace
                    && let Some(ref em) = export_mime
                {
                    tracing::info!("Exporting Workspace file as {em}");
                    drive.files_export(&file_id, em).await.map_err(map_drive_err)?
                } else {
                    tracing::info!("Downloading blob file into memory");
                    drive
                        .files_get_media(&file_id, true)
                        .await
                        .map_err(map_drive_err)?
                };

                if file_bytes.len() > MAX_INLINE_BYTES {
                    return Err(ToolError::user(format!(
                        "File too large for inline transfer ({:.1}MB, limit 100MB).",
                        file_bytes.len() as f64 / 1024.0 / 1024.0
                    )));
                }

                let mut out = Map::new();
                out.insert("fileName".to_string(), Value::String(resolved_file_name.clone()));
                out.insert(
                    "originalMimeType".to_string(),
                    Value::String(original_mime_type),
                );
                out.insert("mimeType".to_string(), Value::String(output_mime.clone()));
                out.insert("sizeBytes".to_string(), json!(file_bytes.len()));
                if is_workspace
                    && let Some(ref em) = export_mime
                {
                    out.insert("exportedAs".to_string(), Value::String(em.clone()));
                }

                if is_text_mime_type(&output_mime) {
                    let text = String::from_utf8_lossy(&file_bytes);
                    out.insert(
                        "textContent".to_string(),
                        Value::String(truncate_chars(&text, MAX_TEXT_EXTRACT_CHARS)),
                    );
                } else {
                    out.insert(
                        "uri".to_string(),
                        Value::String(format!("gdrive:///{file_id}/{resolved_file_name}")),
                    );
                    out.insert(
                        "base64".to_string(),
                        Value::String(BASE64_STANDARD.encode(&file_bytes)),
                    );
                }

                return pretty_json(&Value::Object(out));
            }

            // ---------- Local (stdio) mode: write to disk ----------
            let cwd = std::env::current_dir()
                .map_err(|e| ToolError::user(format!("Failed to determine working directory: {e}")))?;

            let candidate_save_path: PathBuf = match save_path_arg {
                Some(ref sp) => resolve_against(&cwd, Path::new(sp)),
                None => {
                    if is_workspace
                        && let Some(ref em) = export_mime
                    {
                        cwd.join(exported_filename(&file_name, em))
                    } else {
                        cwd.join(&file_name)
                    }
                }
            };

            let roots = parse_download_roots(None, &cwd);
            let resolved_save_path = ensure_within_download_roots(&candidate_save_path, &roots)
                .map_err(ToolError::user)?;
            if let Some(bad) =
                unsafe_segment_below_root(&resolved_save_path, &roots, cfg!(windows))
            {
                return Err(ToolError::user(format!(
                    "Refusing to write to \"{}\": path segment \"{}\" {}.",
                    resolved_save_path.display(),
                    bad.segment,
                    bad.problem
                )));
            }

            if let Some(parent) = resolved_save_path.parent() {
                tokio::fs::create_dir_all(parent).await.map_err(|e| {
                    ToolError::user(format!("Failed to download file: {e}"))
                })?;
            }

            let resp = if is_workspace
                && let Some(ref em) = export_mime
            {
                tracing::info!("Exporting Workspace file as {em}");
                drive
                    .files_export_stream(&file_id, em)
                    .await
                    .map_err(map_drive_err)?
            } else {
                tracing::info!("Downloading blob file");
                drive
                    .files_get_media_stream(&file_id, true)
                    .await
                    .map_err(map_drive_err)?
            };

            let write_result: Result<(), String> = async {
                let mut file = tokio::fs::File::create(&resolved_save_path)
                    .await
                    .map_err(|e| e.to_string())?;
                let mut stream = resp.bytes_stream();
                while let Some(chunk) = stream.next().await {
                    let bytes = chunk.map_err(|e| e.to_string())?;
                    file.write_all(&bytes).await.map_err(|e| e.to_string())?;
                }
                file.flush().await.map_err(|e| e.to_string())?;
                Ok(())
            }
            .await;

            if let Err(err_msg) = write_result {
                let _ = tokio::fs::remove_file(&resolved_save_path).await;
                tracing::error!("Error downloading file {file_id}: {err_msg}");
                return Err(ToolError::user(format!(
                    "Failed to download file: {err_msg}"
                )));
            }

            let size_bytes = tokio::fs::metadata(&resolved_save_path)
                .await
                .map(|m| m.len())
                .map_err(|e| {
                    let _ = std::fs::remove_file(&resolved_save_path);
                    ToolError::user(format!("Failed to download file: {e}"))
                })?;

            let mut text_content: Option<String> = None;
            if extract_text && is_text_mime_type(&output_mime) {
                match tokio::fs::read(&resolved_save_path).await {
                    Ok(bytes) => {
                        let raw = String::from_utf8_lossy(&bytes);
                        text_content = Some(truncate_chars(&raw, MAX_TEXT_EXTRACT_CHARS));
                    }
                    Err(_) => {
                        tracing::warn!(
                            "Could not read text from {}",
                            resolved_save_path.display()
                        );
                    }
                }
            }

            let mut result = Map::new();
            result.insert(
                "savedTo".to_string(),
                Value::String(resolved_save_path.to_string_lossy().into_owned()),
            );
            result.insert("fileName".to_string(), Value::String(file_name));
            result.insert(
                "originalMimeType".to_string(),
                Value::String(original_mime_type),
            );
            result.insert("sizeBytes".to_string(), json!(size_bytes));
            if is_workspace
                && let Some(ref em) = export_mime
            {
                result.insert("exportedAs".to_string(), Value::String(em.clone()));
            }
            if let Some(text) = text_content {
                result.insert("textContent".to_string(), Value::String(text));
            }

            pretty_json(&Value::Object(result))
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_defaults_and_extensions() {
        assert_eq!(
            workspace_export_default("application/vnd.google-apps.document"),
            Some("text/markdown")
        );
        assert_eq!(
            workspace_export_default("application/vnd.google-apps.spreadsheet"),
            Some("text/csv")
        );
        assert_eq!(
            workspace_export_default("application/vnd.google-apps.presentation"),
            Some("text/plain")
        );
        assert_eq!(
            workspace_export_default("application/vnd.google-apps.drawing"),
            Some("image/png")
        );
        assert_eq!(export_mime_to_extension("text/markdown"), Some(".md"));
        assert_eq!(export_mime_to_extension("text/csv"), Some(".csv"));
        assert_eq!(export_mime_to_extension("application/pdf"), Some(".pdf"));
    }

    #[test]
    fn text_mime_detection() {
        for mime in [
            "text/plain",
            "text/csv",
            "text/markdown",
            "text/tab-separated-values",
            "text/html",
            "application/json",
            "application/vnd.google-apps.script+json",
        ] {
            assert!(is_text_mime_type(mime), "expected true for {mime}");
        }
        for mime in [
            "application/pdf",
            "image/png",
            "image/jpeg",
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            "application/octet-stream",
        ] {
            assert!(!is_text_mime_type(mime), "expected false for {mime}");
        }
    }
}
