use std::path::Path;
use std::sync::OnceLock;

use base64::Engine as _;
use base64::alphabet;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use rand::RngCore;
use regex::Regex;
use reqwest::Method;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::error::{ToolError, ToolResult};
use crate::google::gmail::GmailApi;
use crate::google::{ApiResult, GoogleApiError, url_encode_segment};

use super::attachment_guard::{ATTACHMENT_BYTE_LIMIT, load_attachments, parse_attachment_roots};

pub fn find_header_value(headers: Option<&[Value]>, name: &str) -> Option<String> {
    let headers = headers?;
    headers.iter().find_map(|h| {
        let header_name = h.get("name").and_then(Value::as_str)?;
        if header_name.eq_ignore_ascii_case(name) {
            h.get("value")
                .and_then(Value::as_str)
                .map(ToString::to_string)
        } else {
            None
        }
    })
}

pub fn payload_headers(msg: &Value) -> Option<&[Value]> {
    msg.get("payload")
        .and_then(|p| p.get("headers"))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
}

/// Rejects values that would end their header line early: a line break in a
/// subject or recipient adds headers of its own, such as a hidden `Bcc`.
fn reject_header_injection<'a>(
    field: &str,
    values: impl IntoIterator<Item = &'a String>,
) -> ToolResult<()> {
    if values
        .into_iter()
        .any(|v| v.chars().any(|c| c.is_control() && c != '\t'))
    {
        return Err(ToolError::user(format!(
            "{field} must be a single line: line breaks and control characters are not allowed."
        )));
    }
    Ok(())
}

/// Puts a header copied from an existing message (written by its sender) on one line.
fn single_line(value: &str) -> String {
    value
        .split(|c: char| c.is_control())
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// RFC 2047 encoded-word for any non-ASCII content in headers.
pub fn encode_header(value: &str) -> String {
    if value.is_ascii() {
        return value.to_string();
    }
    format!("=?UTF-8?B?{}?=", STANDARD.encode(value.as_bytes()))
}

pub fn attachment_content_type(filename: &str) -> &'static str {
    let ext = Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("pdf") => "application/pdf",
        Some("txt") => "text/plain",
        Some("csv") => "text/csv",
        Some("zip") => "application/zip",
        _ => "application/octet-stream",
    }
}

/// `name="value"` for printable ASCII, otherwise RFC 2231 `name*=UTF-8''...`.
/// Control characters take the encoded form too, so a filename containing CRLF
/// cannot inject headers.
fn mime_parameter(name: &str, value: &str) -> String {
    if value.bytes().all(|b| (0x20..=0x7E).contains(&b)) {
        let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
        return format!("{name}=\"{escaped}\"");
    }
    let mut encoded = String::with_capacity(value.len() * 3);
    for b in value.as_bytes() {
        // Matches encodeURIComponent minus ' ( ) * which RFC 2231 forbids unescaped.
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'!' | b'~') {
            encoded.push(*b as char);
        } else {
            encoded.push_str(&format!("%{b:02X}"));
        }
    }
    format!("{name}*=UTF-8''{encoded}")
}

#[derive(Debug, Clone)]
pub struct MimeAttachment {
    pub filename: String,
    pub content_type: String,
    pub content: Vec<u8>,
}

pub struct MimeMessageOptions<'a> {
    pub to: &'a [String],
    pub cc: Option<&'a [String]>,
    pub bcc: Option<&'a [String]>,
    pub subject: &'a str,
    pub body: &'a str,
    pub in_reply_to: Option<&'a str>,
    pub references: Option<&'a str>,
    pub attachments: &'a [MimeAttachment],
}

/// Plain text/plain without attachments; with attachments, multipart/mixed:
/// the text part first, then one base64 part per file.
pub fn build_mime_message(opts: &MimeMessageOptions<'_>) -> String {
    let boundary = if !opts.attachments.is_empty() {
        let mut bytes = [0u8; 16];
        rand::thread_rng().fill_bytes(&mut bytes);
        Some(format!("mime-boundary-{}", hex::encode(bytes)))
    } else {
        None
    };

    let text_headers = [
        "Content-Type: text/plain; charset=\"UTF-8\"",
        "Content-Transfer-Encoding: 8bit",
    ];

    let mut lines: Vec<String> = Vec::new();
    lines.push(format!("To: {}", opts.to.join(", ")));
    if let Some(cc) = opts.cc
        && !cc.is_empty()
    {
        lines.push(format!("Cc: {}", cc.join(", ")));
    }
    if let Some(bcc) = opts.bcc
        && !bcc.is_empty()
    {
        lines.push(format!("Bcc: {}", bcc.join(", ")));
    }
    lines.push(format!("Subject: {}", encode_header(opts.subject)));
    lines.push("MIME-Version: 1.0".to_string());
    if let Some(ref b) = boundary {
        lines.push(format!("Content-Type: multipart/mixed; boundary=\"{b}\""));
    } else {
        for h in text_headers {
            lines.push(h.to_string());
        }
    }
    if let Some(irt) = opts.in_reply_to
        && !irt.is_empty()
    {
        lines.push(format!("In-Reply-To: {}", single_line(irt)));
    }
    if let Some(refs) = opts.references
        && !refs.is_empty()
    {
        lines.push(format!("References: {}", single_line(refs)));
    }
    lines.push(String::new());

    let Some(b) = boundary else {
        lines.push(opts.body.to_string());
        return lines.join("\r\n");
    };

    lines.push(format!("--{b}"));
    for h in text_headers {
        lines.push(h.to_string());
    }
    lines.push(String::new());
    lines.push(opts.body.to_string());

    for attachment in opts.attachments {
        let b64 = STANDARD.encode(&attachment.content);
        let wrapped = b64
            .as_bytes()
            .chunks(76)
            .map(|chunk| std::str::from_utf8(chunk).unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\r\n");

        lines.push(format!("--{b}"));
        lines.push(format!(
            "Content-Type: {}; {}",
            attachment.content_type,
            mime_parameter("name", &attachment.filename)
        ));
        lines.push("Content-Transfer-Encoding: base64".to_string());
        lines.push(format!(
            "Content-Disposition: attachment; {}",
            mime_parameter("filename", &attachment.filename)
        ));
        lines.push(String::new());
        lines.push(wrapped);
    }

    lines.push(format!("--{b}--"));
    lines.push(String::new());
    lines.join("\r\n")
}

pub fn encode_raw_message(mime: &str) -> String {
    URL_SAFE_NO_PAD.encode(mime.as_bytes())
}

#[derive(Debug, Default)]
pub struct ReplyContext {
    pub thread_id: Option<String>,
    pub in_reply_to: Option<String>,
    pub references: Option<String>,
}

/// Fetches the original message and returns the headers needed to build a
/// threaded reply (Message-Id for In-Reply-To, References chain, threadId).
pub async fn get_reply_context(gmail: &GmailApi, message_id: &str) -> ApiResult<ReplyContext> {
    let query = [
        ("format", "metadata".to_string()),
        ("metadataHeaders", "Message-Id".to_string()),
        ("metadataHeaders", "References".to_string()),
        ("metadataHeaders", "Subject".to_string()),
    ];
    let original = gmail.messages_get(message_id, &query).await?;
    let thread_id = original
        .get("threadId")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let orig_headers = payload_headers(&original);
    let in_reply_to = find_header_value(orig_headers, "Message-Id");
    let orig_refs = find_header_value(orig_headers, "References");
    let ref_parts: Vec<&str> = [orig_refs.as_deref(), in_reply_to.as_deref()]
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty())
        .collect();
    let references = if ref_parts.is_empty() {
        None
    } else {
        Some(ref_parts.join(" "))
    };
    Ok(ReplyContext {
        thread_id,
        in_reply_to,
        references,
    })
}

/// Thread and reply headers of the draft about to be replaced. updateDraft is a
/// full replace, so without these a reply draft drops out of its conversation
/// whenever the caller leaves out replyToMessageId.
pub async fn get_draft_thread_context(gmail: &GmailApi, draft_id: &str) -> ApiResult<ReplyContext> {
    let query = [("format", "metadata".to_string())];
    let draft = gmail.drafts_get(draft_id, &query).await?;
    let message = draft.get("message");
    let headers = message.and_then(payload_headers);
    let thread_id = message
        .and_then(|m| m.get("threadId"))
        .and_then(Value::as_str)
        .map(ToString::to_string);
    Ok(ReplyContext {
        thread_id,
        in_reply_to: find_header_value(headers, "In-Reply-To"),
        references: find_header_value(headers, "References"),
    })
}

pub fn attachments_parameter_schema() -> Value {
    json!({
        "type": "array",
        "items": { "type": "string" },
        "description": format!(
            "Optional absolute paths of local files to attach, such as a screenshot. Only files under \
             the directories in the GMAIL_ATTACHMENT_ROOTS env var can be attached; while it is unset, \
             attachments are refused. Combined limit {ATTACHMENT_BYTE_LIMIT} bytes."
        )
    })
}

pub fn to_parameter_schema() -> Value {
    json!({
        "anyOf": [
            { "type": "string" },
            {
                "type": "array",
                "items": { "type": "string" },
                "minItems": 1
            }
        ],
        "description": "Recipient email address, or an array of recipient email addresses."
    })
}

pub struct DraftRequestArgs {
    pub to: Vec<String>,
    pub subject: String,
    pub body: String,
    pub cc: Option<Vec<String>>,
    pub bcc: Option<Vec<String>>,
    pub reply_to_message_id: Option<String>,
    /// The draft being replaced. Its thread is kept unless reply_to_message_id names another.
    pub draft_id: Option<String>,
    pub attachments: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentSummary {
    pub filename: String,
    pub content_type: String,
    pub size: usize,
}

pub struct PreparedMimeRequest {
    pub message: Value,
    pub media_rfc822: Option<String>,
    pub to_list: Vec<String>,
    pub attachments: Vec<AttachmentSummary>,
}

pub enum ComposeError {
    Invalid(ToolError),
    Api(GoogleApiError),
}

/// Validates and reads attachments, resolves reply threading context (if any),
/// builds the MIME message, and returns the message (plus upload media when
/// there are attachments) ready for messages.send, drafts.create, or
/// drafts.update.
pub async fn prepare_mime_request(
    gmail: &GmailApi,
    args: &DraftRequestArgs,
    is_remote: bool,
) -> Result<PreparedMimeRequest, ComposeError> {
    // Before any Gmail call, so a rejected value costs no request.
    reject_header_injection("to", &args.to)
        .and_then(|()| reject_header_injection("cc", args.cc.iter().flatten()))
        .and_then(|()| reject_header_injection("bcc", args.bcc.iter().flatten()))
        .and_then(|()| reject_header_injection("subject", [&args.subject]))
        .map_err(ComposeError::Invalid)?;
    let files = match args.attachments.as_deref() {
        Some(paths) if !paths.is_empty() => {
            let roots = parse_attachment_roots(None, is_remote).map_err(ComposeError::Invalid)?;
            load_attachments(paths, &roots)
                .await
                .map_err(ComposeError::Invalid)?
        }
        _ => Vec::new(),
    };

    let attachments: Vec<MimeAttachment> = files
        .into_iter()
        .map(|file| {
            // RFC 2231 already keeps a CR or LF out of the headers, but Gmail cuts the
            // displayed name at the first control character.
            let clean_name: String = file
                .filename
                .chars()
                .map(|c| {
                    let code = c as u32;
                    if code <= 0x1F || code == 0x7F { '_' } else { c }
                })
                .collect();
            let content_type = attachment_content_type(&file.filename).to_string();
            MimeAttachment {
                filename: clean_name,
                content_type,
                content: file.content,
            }
        })
        .collect();

    let reply_ctx = if let Some(ref reply_id) = args.reply_to_message_id {
        get_reply_context(gmail, reply_id)
            .await
            .map_err(ComposeError::Api)?
    } else if let Some(ref draft_id) = args.draft_id {
        get_draft_thread_context(gmail, draft_id)
            .await
            .map_err(ComposeError::Api)?
    } else {
        ReplyContext::default()
    };

    let mime = build_mime_message(&MimeMessageOptions {
        to: &args.to,
        cc: args.cc.as_deref(),
        bcc: args.bcc.as_deref(),
        subject: &args.subject,
        body: &args.body,
        in_reply_to: reply_ctx.in_reply_to.as_deref(),
        references: reply_ctx.references.as_deref(),
        attachments: &attachments,
    });

    let summary: Vec<AttachmentSummary> = attachments
        .iter()
        .map(|a| AttachmentSummary {
            filename: a.filename.clone(),
            content_type: a.content_type.clone(),
            size: a.content.len(),
        })
        .collect();

    let mut message = Map::new();
    if let Some(tid) = reply_ctx.thread_id {
        message.insert("threadId".to_string(), Value::String(tid));
    }

    if attachments.is_empty() {
        message.insert("raw".to_string(), Value::String(encode_raw_message(&mime)));
        return Ok(PreparedMimeRequest {
            message: Value::Object(message),
            media_rfc822: None,
            to_list: args.to.clone(),
            attachments: summary,
        });
    }

    // The API reference gives no size limit for `raw` inside a JSON body (one
    // report puts it at 1 MB), while the upload endpoint documents message/* up
    // to 35 MiB, which covers ATTACHMENT_BYTE_LIMIT after base64.
    Ok(PreparedMimeRequest {
        message: Value::Object(message),
        media_rfc822: Some(mime),
        to_list: args.to.clone(),
        attachments: summary,
    })
}

/// Fetches the authenticated user's Gmail profile (`GET /gmail/v1/users/me/profile`).
pub async fn get_user_profile(gmail: &GmailApi) -> ApiResult<Value> {
    let url = format!("{}/gmail/v1/users/me/profile", gmail.client.endpoints.gmail);
    gmail
        .client
        .request_json(Method::GET, &url, &[], None)
        .await
}

/// Creates a draft via Gmail's multipart upload endpoint with `message/rfc822` media.
pub async fn drafts_create_with_media(
    gmail: &GmailApi,
    message: &Value,
    mime: &str,
) -> ApiResult<Value> {
    let url = format!(
        "{}/upload/gmail/v1/users/me/drafts",
        gmail.client.endpoints.gmail
    );
    let query = [("uploadType", "multipart".to_string())];
    gmail
        .client
        .request_multipart_related(
            Method::POST,
            &url,
            &query,
            &json!({ "message": message }),
            "message/rfc822",
            mime.as_bytes(),
        )
        .await
}

/// Updates a draft via Gmail's multipart upload endpoint with `message/rfc822` media.
pub async fn drafts_update_with_media(
    gmail: &GmailApi,
    draft_id: &str,
    message: &Value,
    mime: &str,
) -> ApiResult<Value> {
    let url = format!(
        "{}/upload/gmail/v1/users/me/drafts/{}",
        gmail.client.endpoints.gmail,
        url_encode_segment(draft_id)
    );
    let query = [("uploadType", "multipart".to_string())];
    gmail
        .client
        .request_multipart_related(
            Method::PUT,
            &url,
            &query,
            &json!({ "message": message }),
            "message/rfc822",
            mime.as_bytes(),
        )
        .await
}

pub fn base64url_indifferent_engine() -> GeneralPurpose {
    GeneralPurpose::new(
        &alphabet::URL_SAFE,
        GeneralPurposeConfig::new()
            .with_decode_padding_mode(DecodePaddingMode::Indifferent)
            .with_decode_allow_trailing_bits(true),
    )
}

pub fn decode_base64url(data: Option<&str>) -> String {
    let Some(raw) = data else {
        return String::new();
    };
    if raw.is_empty() {
        return String::new();
    }
    match base64url_indifferent_engine().decode(raw) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(_) => String::new(),
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentMeta {
    pub part_id: Option<String>,
    pub filename: String,
    pub mime_type: String,
    pub size: u64,
    pub attachment_id: Option<String>,
}

pub fn collect_attachments(payload: Option<&Value>) -> Vec<AttachmentMeta> {
    let mut out = Vec::new();
    let Some(root) = payload else {
        return out;
    };

    fn walk(part: &Value, out: &mut Vec<AttachmentMeta>) {
        let filename = part.get("filename").and_then(Value::as_str).unwrap_or("");
        let attachment_id = part
            .get("body")
            .and_then(|b| b.get("attachmentId"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());

        if !filename.is_empty()
            && let Some(att_id) = attachment_id
        {
            out.push(AttachmentMeta {
                part_id: part
                    .get("partId")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                filename: filename.to_string(),
                mime_type: part
                    .get("mimeType")
                    .and_then(Value::as_str)
                    .unwrap_or("application/octet-stream")
                    .to_string(),
                size: part
                    .get("body")
                    .and_then(|b| b.get("size"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                attachment_id: Some(att_id.to_string()),
            });
        }

        if let Some(parts) = part.get("parts").and_then(Value::as_array) {
            for sub in parts {
                walk(sub, out);
            }
        }
    }

    walk(root, &mut out);
    out
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct MessageBody {
    pub text: String,
    pub html: String,
}

/// Walks a Gmail message payload tree and accumulates all text/plain and
/// text/html parts.
pub fn extract_message_body(payload: Option<&Value>) -> MessageBody {
    let mut out = MessageBody::default();
    let Some(root) = payload else {
        return out;
    };

    fn walk(part: &Value, out: &mut MessageBody) {
        let mime = part.get("mimeType").and_then(Value::as_str).unwrap_or("");
        let data = part
            .get("body")
            .and_then(|b| b.get("data"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());

        if mime == "text/plain"
            && let Some(d) = data
        {
            out.text.push_str(&decode_base64url(Some(d)));
        } else if mime == "text/html"
            && let Some(d) = data
        {
            out.html.push_str(&decode_base64url(Some(d)));
        }

        if let Some(parts) = part.get("parts").and_then(Value::as_array) {
            for sub in parts {
                walk(sub, out);
            }
        }
    }

    walk(root, &mut out);
    out
}

fn domain_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"<?([^@<>\s]+)@([^>\s]+)>?").unwrap())
}

pub fn extract_domain(from_header: Option<&str>) -> Option<String> {
    let from = from_header?;
    let caps = domain_regex().captures(from)?;
    caps.get(2).map(|m| m.as_str().to_lowercase())
}

/// Validates that `args` is a JSON object and contains no keys outside `allowed`.
/// Mirrors Zod's `z.strictObject(...)`.
pub fn require_strict_object<'a>(
    args: &'a Value,
    allowed: &[&str],
) -> ToolResult<&'a Map<String, Value>> {
    let obj = args
        .as_object()
        .ok_or_else(|| ToolError::user("Expected tool arguments to be a JSON object."))?;
    let unknown: Vec<&str> = obj
        .keys()
        .map(String::as_str)
        .filter(|k| !allowed.contains(k))
        .collect();
    if !unknown.is_empty() {
        return Err(ToolError::user(format!(
            "Unrecognized key(s) in object: {}",
            unknown
                .iter()
                .map(|k| format!("'{k}'"))
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    Ok(obj)
}

pub fn require_string(obj: &Map<String, Value>, key: &str) -> ToolResult<String> {
    obj.get(key)
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .ok_or_else(|| ToolError::user(format!("Missing or invalid required parameter: {key}")))
}

pub fn require_non_empty_string(obj: &Map<String, Value>, key: &str) -> ToolResult<String> {
    let value = require_string(obj, key)?;
    if value.is_empty() {
        return Err(ToolError::user(format!(
            "Parameter '{key}' must not be empty."
        )));
    }
    Ok(value)
}

pub fn optional_string(obj: &Map<String, Value>, key: &str) -> ToolResult<Option<String>> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(ToolError::user(format!(
            "Parameter '{key}' must be a string."
        ))),
    }
}

pub fn optional_non_empty_string(
    obj: &Map<String, Value>,
    key: &str,
) -> ToolResult<Option<String>> {
    match optional_string(obj, key)? {
        None => Ok(None),
        Some(s) if s.is_empty() => Err(ToolError::user(format!(
            "Parameter '{key}' must not be empty."
        ))),
        Some(s) => Ok(Some(s)),
    }
}

pub fn optional_bool(obj: &Map<String, Value>, key: &str, default: bool) -> ToolResult<bool> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(ToolError::user(format!(
            "Parameter '{key}' must be a boolean."
        ))),
    }
}

pub fn optional_int_range(
    obj: &Map<String, Value>,
    key: &str,
    min: i64,
    max: i64,
    default: i64,
) -> ToolResult<i64> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => {
            let n = v
                .as_i64()
                .ok_or_else(|| ToolError::user(format!("Parameter '{key}' must be an integer.")))?;
            if n < min || n > max {
                return Err(ToolError::user(format!(
                    "Parameter '{key}' must be between {min} and {max}."
                )));
            }
            Ok(n)
        }
    }
}

pub fn optional_string_array(
    obj: &Map<String, Value>,
    key: &str,
) -> ToolResult<Option<Vec<String>>> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(arr)) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                let s = item.as_str().ok_or_else(|| {
                    ToolError::user(format!("Parameter '{key}' must be an array of strings."))
                })?;
                out.push(s.to_string());
            }
            Ok(Some(out))
        }
        Some(_) => Err(ToolError::user(format!(
            "Parameter '{key}' must be an array of strings."
        ))),
    }
}

/// Parses `to: string | string[]` (with min length 1 when array).
pub fn require_to_recipients(obj: &Map<String, Value>) -> ToolResult<Vec<String>> {
    match obj.get("to") {
        Some(Value::String(s)) => Ok(vec![s.clone()]),
        Some(Value::Array(arr)) => {
            if arr.is_empty() {
                return Err(ToolError::user(
                    "Parameter 'to' array must contain at least one recipient.",
                ));
            }
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                let s = item.as_str().ok_or_else(|| {
                    ToolError::user("Parameter 'to' must be a string or an array of strings.")
                })?;
                out.push(s.to_string());
            }
            Ok(out)
        }
        _ => Err(ToolError::user(
            "Missing or invalid required parameter: to (must be a string or non-empty array of strings).",
        )),
    }
}

pub fn pretty_json(value: &Value) -> ToolResult<String> {
    serde_json::to_string_pretty(value)
        .map_err(|e| ToolError::internal(format!("Failed to serialize JSON response: {e}")))
}

/// Inserts a key from `src` into `dst` only if present in `src`, matching JS
/// `JSON.stringify` behavior where `undefined` properties are omitted.
pub fn copy_if_present(dst: &mut Map<String, Value>, src: &Value, key: &str) {
    if let Some(val) = src.get(key) {
        dst.insert(key.to_string(), val.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_breaks_in_headers_are_rejected() {
        for bad in [
            "hi\r\nBcc: evil@x.y",
            "hi\nBcc: evil@x.y",
            "hi\rx",
            "é\n",
            "a\0b",
        ] {
            assert!(
                reject_header_injection("subject", [&bad.to_string()]).is_err(),
                "{bad:?}"
            );
        }
        for ok in ["", "Ciao, è tutto ok 👋", "tab\tis fine"] {
            assert!(reject_header_injection("subject", [&ok.to_string()]).is_ok());
        }
    }

    #[test]
    fn reply_headers_from_other_messages_stay_on_one_line() {
        let mime = build_mime_message(&MimeMessageOptions {
            to: &["a@x.y".to_string()],
            cc: None,
            bcc: None,
            subject: "s",
            body: "b",
            in_reply_to: Some("<1@x>\r\nBcc: evil@x.y"),
            references: Some("<0@x>\r\n <1@x>"),
            attachments: &[],
        });
        assert!(mime.contains("\r\nIn-Reply-To: <1@x> Bcc: evil@x.y\r\n"));
        assert!(mime.contains("\r\nReferences: <0@x> <1@x>\r\n"));
        assert!(!mime.contains("\r\nBcc:"));
    }
}
