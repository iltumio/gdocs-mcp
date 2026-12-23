use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use base64::Engine as _;
use rand::RngCore;
use regex::{Captures, Regex};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;

use crate::config::is_remote_mode;
use crate::error::{ToolError, ToolResult};
use crate::mcp::{ToolContext, ToolRegistry};

use super::attachment_guard::{
    canonicalize_or_resolve, ensure_within_download_roots, is_inside, looks_like_short_name,
    path_list_delimiter, resolve_path, unsafe_segment_below_root, windows_config_file_regex,
    windows_device_regex,
};
use super::helpers::{
    base64url_indifferent_engine, collect_attachments, optional_bool, optional_non_empty_string,
    pretty_json, require_non_empty_string, require_strict_object,
};

// Gmail accepts incoming messages up to 50 MB, so no single attachment can be
// larger. Anything over this did not come from Gmail as documented and is
// refused before it is decoded or written.
pub const ATTACHMENT_DOWNLOAD_BYTE_LIMIT: usize = 50 * 1024 * 1024;

// Bytes, not characters: ext4 and APFS cap a name at 255 bytes of UTF-8.
const MAX_FILENAME_BYTES: usize = 200;

const BOUNDARY_MESSAGE: &str =
    "savePath must stay inside the allowed download directory (GOOGLE_DOCS_MCP_DOWNLOAD_ROOTS).";

fn base64url_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9_-]*={0,2}$").unwrap())
}

fn sanitize_chars_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"[\x00-\x1F\x7F\\/:*?"<>|]|[\p{Cf}\p{Zl}\p{Zp}]"#).unwrap())
}

fn short_name_tilde_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"~(\d+)(\.[^.]*)?$").unwrap())
}

fn truncate_utf8(value: &str, max_bytes: usize) -> String {
    let mut out = String::new();
    let mut bytes = 0usize;
    for ch in value.chars() {
        let size = ch.len_utf8();
        if bytes + size > max_bytes {
            break;
        }
        out.push(ch);
        bytes += size;
    }
    out
}

fn js_extname(filename: &str) -> &str {
    if let Some(dot_idx) = filename.rfind('.')
        && dot_idx > 0
    {
        return &filename[dot_idx..];
    }
    ""
}

/// Turns an attachment's file name, which the sender controls, into a single
/// safe path segment: no directory parts; no control, invisible (bidi override,
/// zero-width) or Windows-invalid characters; no leading dots (so no `.npmrc`
/// or `.envrc`); no trailing dots or spaces; no Windows device names, and no
/// `desktop.ini` or `autorun.inf`; on Windows no 8.3 short-name shape
/// (`Report~1.pdf` becomes `Report_1.pdf`); at most 200 bytes of UTF-8 with
/// the extension kept. Falls back to `attachment` when nothing usable is left.
pub fn sanitize_attachment_filename(name: Option<&str>, is_windows: bool) -> String {
    let replaced = sanitize_chars_regex().replace_all(name.unwrap_or(""), "_");
    let trimmed = replaced.trim().trim_end_matches(['.', ' ']);
    let leading_dots = trimmed.bytes().take_while(|&b| b == b'.').count();
    let mut cleaned = if leading_dots > 0 {
        format!("{}{}", "_".repeat(leading_dots), &trimmed[leading_dots..])
    } else {
        trimmed.to_string()
    };

    if cleaned.is_empty() {
        return "attachment".to_string();
    }
    if windows_device_regex().is_match(&cleaned) || windows_config_file_regex().is_match(&cleaned) {
        cleaned = format!("_{cleaned}");
    }
    if is_windows && looks_like_short_name(&cleaned) {
        cleaned = short_name_tilde_regex()
            .replace(&cleaned, |caps: &Captures<'_>| {
                let digits = &caps[1];
                let ext = caps.get(2).map_or("", |m| m.as_str());
                format!("_{digits}{ext}")
            })
            .into_owned();
    }
    if cleaned.len() > MAX_FILENAME_BYTES {
        let ext = truncate_utf8(js_extname(&cleaned), 20);
        let stem = truncate_utf8(&cleaned, MAX_FILENAME_BYTES.saturating_sub(ext.len()));
        cleaned = format!("{}{}", stem.trim_end_matches(['.', ' ']), ext);
    }
    cleaned
}

/// Decodes Gmail's base64url attachment data, refusing anything malformed or
/// over the size limit before decoding it. An empty attachment is only
/// accepted when Gmail also reports its size as 0.
pub fn decode_attachment_data(
    data: Option<&str>,
    reported_size: Option<u64>,
) -> ToolResult<Vec<u8>> {
    let Some(raw) = data.filter(|s| !s.is_empty()) else {
        if reported_size == Some(0) {
            return Ok(Vec::new());
        }
        return Err(ToolError::user(
            "Gmail returned no data for this attachment.",
        ));
    };

    // A length of 4n+1 cannot come out of any base64 encoder.
    if !base64url_regex().is_match(raw) || raw.trim_end_matches('=').len() % 4 == 1 {
        return Err(ToolError::user(
            "Gmail returned attachment data that is not valid base64url.",
        ));
    }

    // base64 grows data by 4/3, so this bounds the decoded size without decoding.
    if (raw.len() * 3) / 4 > ATTACHMENT_DOWNLOAD_BYTE_LIMIT + 2 {
        return Err(ToolError::user(format!(
            "Attachment is over the {ATTACHMENT_DOWNLOAD_BYTE_LIMIT}-byte limit and was not saved."
        )));
    }

    let bytes = base64url_indifferent_engine().decode(raw).map_err(|_| {
        ToolError::user("Gmail returned attachment data that is not valid base64url.")
    })?;

    if bytes.len() > ATTACHMENT_DOWNLOAD_BYTE_LIMIT {
        return Err(ToolError::user(format!(
            "Attachment is over the {ATTACHMENT_DOWNLOAD_BYTE_LIMIT}-byte limit and was not saved."
        )));
    }

    Ok(bytes)
}

/// Best effort: tags the file the way a browser tags a download, so the OS
/// warns before an attachment such as `invoice.pdf.app` or `.exe` is run.
/// macOS gets the `com.apple.quarantine` attribute, Windows a Zone.Identifier
/// stream (Mark of the Web). Never fails the download.
pub async fn mark_as_downloaded(target: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        use std::time::Duration;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| format!("{:x}", d.as_secs()))
            .unwrap_or_else(|_| "0".to_string());
        let attr = format!("0081;{stamp};google-docs-mcp;");
        let fut = tokio::process::Command::new("/usr/bin/xattr")
            .args(["-s", "-w", "com.apple.quarantine", &attr])
            .arg(target)
            .output();
        matches!(
            tokio::time::timeout(Duration::from_secs(5), fut).await,
            Ok(Ok(out)) if out.status.success()
        )
    }
    #[cfg(target_os = "windows")]
    {
        let ads = format!("{}:Zone.Identifier", target.display());
        tokio::fs::write(ads, "[ZoneTransfer]\r\nZoneId=3\r\n")
            .await
            .is_ok()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = target;
        false
    }
}

/// Parses `GOOGLE_DOCS_MCP_DOWNLOAD_ROOTS` for attachment downloads.
/// Fails closed when unset, relative, or containing the home directory.
pub fn parse_attachment_download_roots(value: Option<&str>) -> ToolResult<Vec<PathBuf>> {
    let env_val;
    let raw = match value {
        Some(v) => v,
        None => {
            env_val = std::env::var("GOOGLE_DOCS_MCP_DOWNLOAD_ROOTS").unwrap_or_default();
            &env_val
        }
    };

    let entries: Vec<&str> = raw
        .split(path_list_delimiter())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();

    if entries.is_empty() {
        return Err(ToolError::user(
            "Attachment downloads are disabled because GOOGLE_DOCS_MCP_DOWNLOAD_ROOTS is not set. Set \
             it in the MCP server env to an absolute folder that only holds downloads, delimited by \
             \":\" (\";\" on Windows).",
        ));
    }

    let home = dirs::home_dir()
        .map(|h| canonicalize_or_resolve(&h))
        .unwrap_or_else(|| PathBuf::from("/"));

    let mut roots = Vec::with_capacity(entries.len());
    for entry in entries {
        let entry_path = Path::new(entry);
        if !entry_path.is_absolute() {
            return Err(ToolError::user(format!(
                "GOOGLE_DOCS_MCP_DOWNLOAD_ROOTS entries must be absolute paths for attachment downloads, got \"{entry}\"."
            )));
        }
        let root = canonicalize_or_resolve(entry_path);
        if is_inside(&home, &root) {
            return Err(ToolError::user(format!(
                "GOOGLE_DOCS_MCP_DOWNLOAD_ROOTS entry \"{entry}\" contains the home directory, so a sender \
                 could write anywhere in it. List a folder that only holds downloads."
            )));
        }
        roots.push(resolve_path(entry_path));
    }

    Ok(roots)
}

/// Confines a destination: inside a download root, and no unsafe segment below
/// it. The error never echoes resolved paths or roots, so it cannot be used to
/// probe the disk.
fn confine(target: &Path, roots: &[PathBuf]) -> ToolResult<PathBuf> {
    let resolved = ensure_within_download_roots(target, roots)
        .map_err(|_| ToolError::user(BOUNDARY_MESSAGE))?;

    if let Some(unsafe_seg) = unsafe_segment_below_root(&resolved, roots, cfg!(windows)) {
        return Err(ToolError::user(format!(
            "savePath may not use \"{}\": it {}. Hidden files and folders \
             such as .git or .npmrc, and desktop.ini or autorun.inf, are refused because attachments \
             are untrusted.",
            unsafe_seg.segment, unsafe_seg.problem
        )));
    }

    Ok(resolved)
}

/// Refuses a symlink or directory at the destination, and an existing file unless overwriting.
fn check_destination(target: &Path, overwrite: bool) -> ToolResult<()> {
    // symlink_metadata (lstat), not exists: a dangling symlink must not slip through as "absent".
    let existing = match std::fs::symlink_metadata(target) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        Err(_) => return Ok(()),
    };

    if existing.file_type().is_symlink() {
        return Err(ToolError::user(format!(
            "\"{}\" is a symbolic link. Choose another savePath.",
            target.display()
        )));
    }
    if existing.is_dir() {
        return Err(ToolError::user(format!(
            "\"{}\" is a directory.",
            target.display()
        )));
    }
    if !overwrite {
        return Err(ToolError::user(format!(
            "\"{}\" already exists. Pass overwrite: true to replace it, or choose another savePath.",
            target.display()
        )));
    }
    Ok(())
}

fn open_exclusive_new_file(path: &Path) -> std::io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o644)
            .custom_flags(super::attachment_guard::o_nofollow_flag());
    }
    opts.open(path)
}

fn is_no_hard_links_error(err: &std::io::Error) -> bool {
    if matches!(
        err.kind(),
        ErrorKind::PermissionDenied | ErrorKind::Unsupported
    ) {
        return true;
    }
    // EPERM(1), EACCES(13), ENOSYS(38 Linux / 78 macOS), EOPNOTSUPP(95 Linux / 45 macOS)
    matches!(err.raw_os_error(), Some(1 | 13 | 38 | 45 | 78 | 95))
}

fn map_write_io_error(err: &std::io::Error, target: &Path) -> ToolError {
    if err.kind() == ErrorKind::AlreadyExists {
        return ToolError::user(format!(
            "\"{}\" already exists. Pass overwrite: true to replace it, or choose another savePath.",
            target.display()
        ));
    }
    // ELOOP: 40 on Linux, 62 on macOS
    if matches!(err.raw_os_error(), Some(40 | 62)) {
        return ToolError::user(format!(
            "\"{}\" is a symbolic link. Choose another savePath.",
            target.display()
        ));
    }
    // EISDIR: 21 on Unix
    if err.raw_os_error() == Some(21) {
        return ToolError::user(format!("\"{}\" is a directory.", target.display()));
    }
    let code = match err.kind() {
        ErrorKind::PermissionDenied => "EACCES".to_string(),
        ErrorKind::NotFound => "ENOENT".to_string(),
        ErrorKind::OutOfMemory => "ENOMEM".to_string(),
        ErrorKind::WriteZero => "EIO".to_string(),
        _ => err
            .raw_os_error()
            .map(|c| format!("errno {c}"))
            .unwrap_or_else(|| "unknown error".to_string()),
    };
    ToolError::user(format!("Could not save the attachment ({code})."))
}

/// Writes `bytes` to a new temp file next to `target`, tags it as downloaded,
/// then moves it into place. Returns whether the tag was set.
async fn write_atomically(
    target: &Path,
    bytes: &[u8],
    overwrite: bool,
    roots: &[PathBuf],
) -> ToolResult<bool> {
    let dir = target
        .parent()
        .ok_or_else(|| ToolError::user(BOUNDARY_MESSAGE))?;
    confine(dir, roots)?;
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|e| map_write_io_error(&e, target))?;
    confine(dir, roots)?;
    check_destination(target, overwrite)?;

    let mut rand_bytes = [0u8; 8];
    rand::thread_rng().fill_bytes(&mut rand_bytes);
    let temp = dir.join(format!(".{}.download-part", hex::encode(rand_bytes)));

    let result: ToolResult<bool> = async {
        let temp_for_open = temp.clone();
        let std_file = tokio::task::spawn_blocking(move || open_exclusive_new_file(&temp_for_open))
            .await
            .map_err(|_| ToolError::user("Could not save the attachment (unknown error)."))?
            .map_err(|e| map_write_io_error(&e, target))?;

        let mut file = tokio::fs::File::from_std(std_file);
        file.write_all(bytes)
            .await
            .map_err(|e| map_write_io_error(&e, target))?;
        file.flush()
            .await
            .map_err(|e| map_write_io_error(&e, target))?;
        drop(file);

        let tagged = mark_as_downloaded(&temp).await;

        if overwrite {
            tokio::fs::rename(&temp, target)
                .await
                .map_err(|e| map_write_io_error(&e, target))?;
            return Ok(tagged);
        }

        match tokio::fs::hard_link(&temp, target).await {
            Ok(()) => Ok(tagged),
            Err(link_err) if is_no_hard_links_error(&link_err) => {
                // Some filesystems (FAT, exFAT, some network shares) have no hard links.
                let target_for_open = target.to_path_buf();
                let std_out =
                    tokio::task::spawn_blocking(move || open_exclusive_new_file(&target_for_open))
                        .await
                        .map_err(|_| {
                            ToolError::user("Could not save the attachment (unknown error).")
                        })?
                        .map_err(|e| map_write_io_error(&e, target))?;

                let mut out = tokio::fs::File::from_std(std_out);
                let write_res = async {
                    out.write_all(bytes).await?;
                    out.flush().await
                }
                .await;
                drop(out);

                if let Err(fallback_err) = write_res {
                    // O_EXCL means this call created the file, so a partial one is ours to remove.
                    let _ = tokio::fs::remove_file(target).await;
                    return Err(map_write_io_error(&fallback_err, target));
                }

                Ok(mark_as_downloaded(target).await)
            }
            Err(link_err) => Err(map_write_io_error(&link_err, target)),
        }
    }
    .await;

    let _ = tokio::fs::remove_file(&temp).await;
    result
}

fn is_directory_target(save_path: &str) -> bool {
    if save_path.ends_with('/') || save_path.ends_with(std::path::MAIN_SEPARATOR) {
        return true;
    }
    std::fs::metadata(save_path)
        .map(|m| m.is_dir())
        .unwrap_or(false)
}

fn is_windows_unc_path(save_path: &str) -> bool {
    let bytes = save_path.as_bytes();
    bytes.len() >= 2
        && (bytes[0] == b'\\' || bytes[0] == b'/')
        && (bytes[1] == b'\\' || bytes[1] == b'/')
}

pub fn register_download_message_attachment(registry: &mut ToolRegistry) {
    registry.add(
        "downloadMessageAttachment",
        "Downloads one attachment of a Gmail message to a local file. Get messageId and partId \
         (or attachmentId) from getMessage. Returns the saved path, size in bytes, and MIME type. \
         Will not overwrite an existing file unless overwrite is true. Requires \
         GOOGLE_DOCS_MCP_DOWNLOAD_ROOTS to be set. Not available in remote (httpStream) mode.",
        json!({
            "type": "object",
            "properties": {
                "messageId": {
                    "type": "string",
                    "minLength": 1,
                    "description": "The Gmail message ID, from listMessages or getMessage."
                },
                "partId": {
                    "type": "string",
                    "minLength": 1,
                    "description": "The partId of the attachment from getMessage. Preferred: Gmail issues a new attachmentId on every fetch, so partId is the stable way to pick an attachment."
                },
                "attachmentId": {
                    "type": "string",
                    "minLength": 1,
                    "description": "The attachmentId from getMessage. Only used when partId is not given; the file name and MIME type can then only be found if the ID still matches."
                },
                "savePath": {
                    "type": "string",
                    "minLength": 1,
                    "description": "Local file path, or an existing directory (or a path ending in \"/\"), to save to. In a directory the attachment's sanitized file name is used. Must stay inside GOOGLE_DOCS_MCP_DOWNLOAD_ROOTS, which must be set for this tool. Hidden files and folders (any part starting with \".\") are refused."
                },
                "overwrite": {
                    "type": "boolean",
                    "default": false,
                    "description": "Replace an existing file at the destination. Defaults to false."
                }
            },
            "required": ["messageId", "savePath"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let obj = require_strict_object(
                &args,
                &[
                    "messageId",
                    "partId",
                    "attachmentId",
                    "savePath",
                    "overwrite",
                ],
            )?;
            let message_id = require_non_empty_string(obj, "messageId")?;
            let part_id = optional_non_empty_string(obj, "partId")?;
            let attachment_id_arg = optional_non_empty_string(obj, "attachmentId")?;
            let raw_save_path = require_non_empty_string(obj, "savePath")?;
            let overwrite = optional_bool(obj, "overwrite", false)?;

            if part_id.is_none() && attachment_id_arg.is_none() {
                return Err(ToolError::user(
                    "Pass partId (preferred) or attachmentId from getMessage.",
                ));
            }

            if ctx.is_remote || is_remote_mode() {
                return Err(ToolError::user(
                    "downloadMessageAttachment is not available when the server runs in httpStream mode.",
                ));
            }

            if cfg!(windows) && is_windows_unc_path(&raw_save_path) {
                return Err(ToolError::user("savePath may not be a network (UNC) path."));
            }

            // Local checks first: nothing outside the roots is stat'ed, and no API
            // call is made for a destination that would be refused anyway.
            let roots = parse_attachment_download_roots(None)?;
            let save_path = confine(Path::new(&raw_save_path), &roots)?;
            let into_directory = is_directory_target(&raw_save_path);
            if !into_directory {
                check_destination(&save_path, overwrite)?;
            }

            let gmail = ctx.google().gmail();
            tracing::info!("Downloading attachment from Gmail message {}", message_id);

            let map_api_err = |err: crate::google::GoogleApiError| {
                tracing::error!("Error downloading Gmail attachment: {}", err.message);
                match err.status {
                    Some(404) => ToolError::user(format!(
                        "Gmail message or attachment not found (message ID: {message_id})."
                    )),
                    Some(403) => ToolError::user(
                        "Permission denied. Confirm the gmail.modify scope was granted.",
                    ),
                    _ => ToolError::user(format!(
                        "Failed to download Gmail attachment: {}",
                        err.message
                    )),
                }
            };

            let message = gmail
                .messages_get(&message_id, &[("format", "full".to_string())])
                .await
                .map_err(map_api_err)?;

            let parts = collect_attachments(message.get("payload"));
            let part = if let Some(ref pid) = part_id {
                parts.iter().find(|p| p.part_id.as_deref() == Some(pid.as_str()))
            } else {
                parts
                    .iter()
                    .find(|p| p.attachment_id.as_deref() == attachment_id_arg.as_deref())
            };

            if let Some(ref pid) = part_id
                && part.and_then(|p| p.attachment_id.as_deref()).is_none()
            {
                return Err(ToolError::user(format!(
                    "Message {message_id} has no attachment with partId \"{pid}\"."
                )));
            }

            // With partId, download the ID Gmail just issued for that part, so the
            // bytes always belong to the part whose name and MIME type are reported.
            let attachment_id = if part_id.is_some() {
                part.and_then(|p| p.attachment_id.as_deref())
                    .unwrap_or("")
                    .to_string()
            } else {
                attachment_id_arg.unwrap_or_default()
            };

            if let Some(p) = part
                && p.size > ATTACHMENT_DOWNLOAD_BYTE_LIMIT as u64
            {
                return Err(ToolError::user(format!(
                    "Attachment is {} bytes, over the {ATTACHMENT_DOWNLOAD_BYTE_LIMIT}-byte limit.",
                    p.size
                )));
            }

            let target = if into_directory {
                let Some(p) = part else {
                    return Err(ToolError::user(
                        "Could not match attachmentId to a file name (Gmail issues a new attachmentId on \
                         every fetch). Pass partId from getMessage, or give savePath as a full file path.",
                    ));
                };
                // The file name comes from the sender: sanitize, then confine again.
                let safe_name = sanitize_attachment_filename(Some(&p.filename), cfg!(windows));
                let joined = save_path.join(safe_name);
                let confined = confine(&joined, &roots)?;
                check_destination(&confined, overwrite)?;
                confined
            } else {
                save_path
            };

            let response = gmail
                .attachments_get(&message_id, &attachment_id)
                .await
                .map_err(map_api_err)?;

            let raw_data = response.get("data").and_then(Value::as_str);
            let reported_size = response.get("size").and_then(Value::as_u64);
            let bytes = decode_attachment_data(raw_data, reported_size)?;

            let marked_as_downloaded = write_atomically(&target, &bytes, overwrite, &roots).await?;

            tracing::info!("Saved {} bytes to {}", bytes.len(), target.display());
            let filename = target
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let mime_type = part
                .map(|p| p.mime_type.as_str())
                .unwrap_or("application/octet-stream");

            pretty_json(&json!({
                "savedTo": target.to_string_lossy(),
                "filename": filename,
                "mimeType": mime_type,
                "sizeBytes": bytes.len(),
                "markedAsDownloaded": marked_as_downloaded,
            }))
        },
    );
}
