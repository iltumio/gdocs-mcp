pub mod calendar;
pub mod docs;
pub mod drive;
pub mod gmail;
pub mod script;
pub mod sheets;

use std::sync::Arc;
use std::time::Duration;

use rand::Rng;
use reqwest::{Method, RequestBuilder, Response};
use serde_json::Value;

use crate::auth::AuthProvider;
use crate::error::ToolError;

#[derive(Debug, Clone)]
pub struct GoogleEndpoints {
    pub docs: String,
    pub drive: String,
    pub sheets: String,
    pub gmail: String,
    pub calendar: String,
    pub script: String,
}

impl Default for GoogleEndpoints {
    fn default() -> Self {
        Self {
            docs: "https://docs.googleapis.com".to_string(),
            drive: "https://www.googleapis.com".to_string(),
            sheets: "https://sheets.googleapis.com".to_string(),
            gmail: "https://gmail.googleapis.com".to_string(),
            calendar: "https://www.googleapis.com".to_string(),
            script: "https://script.googleapis.com".to_string(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct GoogleApiError {
    pub status: Option<u16>,
    pub message: String,
    pub raw_body: Option<String>,
}

impl std::fmt::Display for GoogleApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for GoogleApiError {}

impl From<GoogleApiError> for ToolError {
    fn from(err: GoogleApiError) -> Self {
        ToolError::User(err.message)
    }
}

pub type ApiResult<T = Value> = Result<T, GoogleApiError>;

/// Limit for a whole JSON request. Downloads have none, only the client's limit
/// on how long the connection may stay silent.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_RETRIES: u32 = 3;
/// Longest `Retry-After` worth waiting for: MCP clients give up on slow calls.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(20);

/// HTTP client for Google. No overall timeout, which would cut long downloads.
pub fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(REQUEST_TIMEOUT)
        .build()
        .expect("Failed to construct HTTP client")
}

#[derive(Clone)]
pub struct GoogleClients {
    pub http: reqwest::Client,
    pub auth: Arc<AuthProvider>,
    pub endpoints: GoogleEndpoints,
    retry_delay: Duration,
}

impl GoogleClients {
    pub fn new(http: reqwest::Client, auth: Arc<AuthProvider>) -> Self {
        Self {
            http,
            auth,
            endpoints: GoogleEndpoints::default(),
            retry_delay: Duration::from_secs(1),
        }
    }

    /// Wait before the first retry; it doubles each time. Defaults to one second.
    pub fn with_retry_delay(mut self, delay: Duration) -> Self {
        self.retry_delay = delay;
        self
    }

    pub fn with_endpoints(mut self, endpoints: GoogleEndpoints) -> Self {
        self.endpoints = endpoints;
        self
    }

    pub async fn access_token(&self) -> ApiResult<String> {
        self.auth.access_token().await.map_err(|e| GoogleApiError {
            status: Some(401),
            message: e.to_string(),
            raw_body: None,
        })
    }

    pub fn docs(&self) -> docs::DocsApi {
        docs::DocsApi {
            client: self.clone(),
        }
    }

    pub fn drive(&self) -> drive::DriveApi {
        drive::DriveApi {
            client: self.clone(),
        }
    }

    pub fn sheets(&self) -> sheets::SheetsApi {
        sheets::SheetsApi {
            client: self.clone(),
        }
    }

    pub fn gmail(&self) -> gmail::GmailApi {
        gmail::GmailApi {
            client: self.clone(),
        }
    }

    pub fn calendar(&self) -> calendar::CalendarApi {
        calendar::CalendarApi {
            client: self.clone(),
        }
    }

    pub fn script(&self) -> script::ScriptApi {
        script::ScriptApi {
            client: self.clone(),
        }
    }

    /// Waits before retry number `retry` (from 0), or returns false if the server
    /// asks for a longer wait than is reasonable.
    async fn wait_before_retry(&self, retry: u32, retry_after: Option<Duration>) -> bool {
        if retry_after.is_some_and(|d| d > MAX_RETRY_AFTER) {
            return false;
        }
        let jitter = rand::thread_rng().gen_range(1.0..1.25);
        let backoff = (self.retry_delay * 2u32.pow(retry)).mul_f64(jitter);
        tokio::time::sleep(retry_after.unwrap_or_default().max(backoff)).await;
        true
    }

    /// Sends a request and returns the response if its status is a success.
    ///
    /// Refreshes the access token once on a 401. Temporary failures are retried,
    /// but a write only when it cannot have been applied: retrying it otherwise
    /// could send the same email twice.
    async fn send(
        &self,
        method: &Method,
        url: &str,
        query: &[(&str, String)],
        prepare: impl Fn(RequestBuilder) -> RequestBuilder,
    ) -> ApiResult<Response> {
        let is_read = method == Method::GET;
        let mut refreshed = false;
        let mut retry = 0;
        loop {
            let token = self.access_token().await?;
            let request = self
                .http
                .request(method.clone(), url)
                .bearer_auth(&token)
                .query(query);

            let resp = match prepare(request).send().await {
                Ok(resp) => resp,
                Err(e) => {
                    let not_sent = e.is_connect();
                    if (not_sent || (is_read && !e.is_timeout()))
                        && retry < MAX_RETRIES
                        && self.wait_before_retry(retry, None).await
                    {
                        retry += 1;
                        continue;
                    }
                    return Err(GoogleApiError {
                        status: None,
                        message: format!(
                            "HTTP request failed: {}.{}",
                            describe_error(&e),
                            if is_read || not_sent {
                                ""
                            } else {
                                MAY_HAVE_APPLIED
                            }
                        ),
                        raw_body: None,
                    });
                }
            };

            let status = resp.status();
            if status.is_success() {
                return Ok(resp);
            }
            if status == 401 && !refreshed && matches!(self.auth.refresh().await, Ok(Some(_))) {
                refreshed = true;
                continue;
            }

            let retry_after = resp
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok()?.parse().ok())
                .map(Duration::from_secs);
            // The HTTP status is what matters here, even if the body was cut short.
            let body = resp.text().await.unwrap_or_default();
            let temporary = is_rate_limited(status.as_u16(), &body)
                || (is_read && matches!(status.as_u16(), 408 | 500 | 502 | 503 | 504));
            if temporary && retry < MAX_RETRIES && self.wait_before_retry(retry, retry_after).await
            {
                retry += 1;
                continue;
            }
            return Err(parse_google_error(status.as_u16(), &body));
        }
    }

    pub async fn request_json(
        &self,
        method: Method,
        url: &str,
        query: &[(&str, String)],
        body: Option<&Value>,
    ) -> ApiResult<Value> {
        let mut retry = 0;
        loop {
            let resp = self
                .send(&method, url, query, |req| {
                    let req = req.timeout(REQUEST_TIMEOUT);
                    match body {
                        Some(b) => req.json(b),
                        None => req,
                    }
                })
                .await?;
            match read_json_response(&method, resp).await {
                // Broken body: only a read can be repeated safely.
                Err(e)
                    if method == Method::GET
                        && e.raw_body.is_none()
                        && retry < MAX_RETRIES
                        && self.wait_before_retry(retry, None).await =>
                {
                    retry += 1;
                }
                result => return result,
            }
        }
    }

    pub async fn request_bytes(
        &self,
        method: Method,
        url: &str,
        query: &[(&str, String)],
    ) -> ApiResult<(bytes::Bytes, Option<String>)> {
        let resp = self.send(&method, url, query, |req| req).await?;
        let status = resp.status().as_u16();
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(ToString::to_string);
        let data = resp.bytes().await.map_err(|e| GoogleApiError {
            status: Some(status),
            message: format!("Failed to read response bytes: {}", describe_error(&e)),
            raw_body: None,
        })?;
        Ok((data, content_type))
    }

    pub async fn request_stream(
        &self,
        method: Method,
        url: &str,
        query: &[(&str, String)],
    ) -> ApiResult<Response> {
        self.send(&method, url, query, |req| req).await
    }

    pub async fn request_multipart_related(
        &self,
        method: Method,
        url: &str,
        query: &[(&str, String)],
        metadata: &Value,
        media_mime: &str,
        media_bytes: &[u8],
    ) -> ApiResult<Value> {
        let boundary = "gdoc_mcp_multipart_boundary_7f3a9c";
        let mut body = Vec::new();
        let meta_json = serde_json::to_string(metadata).unwrap_or_else(|_| "{}".to_string());
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n{meta_json}\r\n--{boundary}\r\nContent-Type: {media_mime}\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(media_bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

        let content_type = format!("multipart/related; boundary={boundary}");
        self.request_media_upload(method, url, query, &content_type, &body)
            .await
    }

    pub async fn request_media_upload(
        &self,
        method: Method,
        url: &str,
        query: &[(&str, String)],
        media_mime: &str,
        media_bytes: &[u8],
    ) -> ApiResult<Value> {
        let body = bytes::Bytes::copy_from_slice(media_bytes);
        let resp = self
            .send(&method, url, query, |req| {
                req.header(reqwest::header::CONTENT_TYPE, media_mime)
                    .body(body.clone())
            })
            .await?;
        read_json_response(&method, resp).await
    }
}

const MAY_HAVE_APPLIED: &str = " The change may have been applied: check before retrying.";

/// The error with its cause: reqwest's own text only says "error sending request".
fn describe_error(e: &reqwest::Error) -> String {
    let mut text = e.to_string();
    let mut source = std::error::Error::source(e);
    while let Some(cause) = source {
        text = format!("{text}: {cause}");
        source = cause.source();
    }
    text
}

/// Rate limits are refusals, so even writes can be retried. Drive, Gmail and
/// Calendar also report them as 403. A daily quota does not come back in seconds.
fn is_rate_limited(status: u16, body: &str) -> bool {
    status == 429
        || (status == 403
            && (body.contains("\"rateLimitExceeded\"")
                || body.contains("\"userRateLimitExceeded\"")))
}

pub fn url_encode_segment(segment: &str) -> String {
    url::form_urlencoded::byte_serialize(segment.as_bytes()).collect()
}

/// Reads a successful JSON API response, never mistaking a broken body for an empty one.
///
/// An empty body is only valid for writes (e.g. `204 No Content` on deletes),
/// where it yields `Value::Null`.
async fn read_json_response(method: &Method, resp: Response) -> ApiResult<Value> {
    let status = resp.status().as_u16();
    let is_read = method == Method::GET;
    let text = resp.text().await.map_err(|e| GoogleApiError {
        status: Some(status),
        message: format!(
            "The connection was interrupted while reading the Google API response: {}.{}",
            describe_error(&e),
            if is_read { "" } else { MAY_HAVE_APPLIED }
        ),
        raw_body: None,
    })?;

    if text.trim().is_empty() {
        if is_read {
            return Err(GoogleApiError {
                status: Some(status),
                message: "Google API returned an empty response.".to_string(),
                raw_body: None,
            });
        }
        return Ok(Value::Null);
    }
    serde_json::from_str(&text).map_err(|e| GoogleApiError {
        status: Some(status),
        message: format!("Invalid JSON response from Google API: {e}"),
        raw_body: Some(text),
    })
}

fn parse_google_error(status: u16, body: &str) -> GoogleApiError {
    if let Ok(val) = serde_json::from_str::<Value>(body) {
        if let Some(msg) = val
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(|m| m.as_str())
        {
            return GoogleApiError {
                status: Some(status),
                message: msg.to_string(),
                raw_body: Some(body.to_string()),
            };
        }
        if let Some(msg) = val.get("error_description").and_then(|m| m.as_str()) {
            return GoogleApiError {
                status: Some(status),
                message: msg.to_string(),
                raw_body: Some(body.to_string()),
            };
        }
    }
    let trimmed = body.trim();
    GoogleApiError {
        status: Some(status),
        message: if trimmed.is_empty() {
            format!("Google API error (HTTP {status})")
        } else {
            format!("Google API error (HTTP {status}): {trimmed}")
        },
        raw_body: Some(body.to_string()),
    }
}
