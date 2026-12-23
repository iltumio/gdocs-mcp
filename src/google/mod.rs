pub mod calendar;
pub mod docs;
pub mod drive;
pub mod gmail;
pub mod script;
pub mod sheets;

use std::sync::Arc;

use reqwest::Method;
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

#[derive(Clone)]
pub struct GoogleClients {
    pub http: reqwest::Client,
    pub auth: Arc<AuthProvider>,
    pub endpoints: GoogleEndpoints,
}

impl GoogleClients {
    pub fn new(http: reqwest::Client, auth: Arc<AuthProvider>) -> Self {
        Self {
            http,
            auth,
            endpoints: GoogleEndpoints::default(),
        }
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
        docs::DocsApi { client: self.clone() }
    }

    pub fn drive(&self) -> drive::DriveApi {
        drive::DriveApi { client: self.clone() }
    }

    pub fn sheets(&self) -> sheets::SheetsApi {
        sheets::SheetsApi { client: self.clone() }
    }

    pub fn gmail(&self) -> gmail::GmailApi {
        gmail::GmailApi { client: self.clone() }
    }

    pub fn calendar(&self) -> calendar::CalendarApi {
        calendar::CalendarApi { client: self.clone() }
    }

    pub fn script(&self) -> script::ScriptApi {
        script::ScriptApi { client: self.clone() }
    }

    pub async fn request_json(
        &self,
        method: Method,
        url: &str,
        query: &[(&str, String)],
        body: Option<&Value>,
    ) -> ApiResult<Value> {
        let mut attempt = 0;
        loop {
            let token = self.access_token().await?;
            let mut req = self.http.request(method.clone(), url).bearer_auth(&token);
            if !query.is_empty() {
                req = req.query(query);
            }
            if let Some(b) = body {
                req = req.json(b);
            }
            let resp = req.send().await.map_err(|e| GoogleApiError {
                status: None,
                message: format!("HTTP request failed: {e}"),
                raw_body: None,
            })?;

            let status = resp.status().as_u16();
            if status == 401 && attempt == 0 {
                if let Ok(Some(_)) = self.auth.refresh().await {
                    attempt += 1;
                    continue;
                }
            }

            return read_json_response(&method, resp).await;
        }
    }

    pub async fn request_bytes(
        &self,
        method: Method,
        url: &str,
        query: &[(&str, String)],
    ) -> ApiResult<(bytes::Bytes, Option<String>)> {
        let mut attempt = 0;
        loop {
            let token = self.access_token().await?;
            let mut req = self.http.request(method.clone(), url).bearer_auth(&token);
            if !query.is_empty() {
                req = req.query(query);
            }
            let resp = req.send().await.map_err(|e| GoogleApiError {
                status: None,
                message: format!("HTTP request failed: {e}"),
                raw_body: None,
            })?;

            let status = resp.status().as_u16();
            if status == 401 && attempt == 0 {
                if let Ok(Some(_)) = self.auth.refresh().await {
                    attempt += 1;
                    continue;
                }
            }

            let content_type = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .map(ToString::to_string);

            if !(200..300).contains(&status) {
                let text = resp.text().await.unwrap_or_default();
                return Err(parse_google_error(status, &text));
            }

            let data = resp.bytes().await.map_err(|e| GoogleApiError {
                status: Some(status),
                message: format!("Failed to read response bytes: {e}"),
                raw_body: None,
            })?;
            return Ok((data, content_type));
        }
    }

    pub async fn request_stream(
        &self,
        method: Method,
        url: &str,
        query: &[(&str, String)],
    ) -> ApiResult<reqwest::Response> {
        let mut attempt = 0;
        loop {
            let token = self.access_token().await?;
            let mut req = self.http.request(method.clone(), url).bearer_auth(&token);
            if !query.is_empty() {
                req = req.query(query);
            }
            let resp = req.send().await.map_err(|e| GoogleApiError {
                status: None,
                message: format!("HTTP request failed: {e}"),
                raw_body: None,
            })?;

            let status = resp.status().as_u16();
            if status == 401 && attempt == 0 {
                if let Ok(Some(_)) = self.auth.refresh().await {
                    attempt += 1;
                    continue;
                }
            }

            if !(200..300).contains(&status) {
                let text = resp.text().await.unwrap_or_default();
                return Err(parse_google_error(status, &text));
            }

            return Ok(resp);
        }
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

        let mut attempt = 0;
        loop {
            let token = self.access_token().await?;
            let mut req = self
                .http
                .request(method.clone(), url)
                .bearer_auth(&token)
                .header(reqwest::header::CONTENT_TYPE, &content_type)
                .body(body.clone());
            if !query.is_empty() {
                req = req.query(query);
            }
            let resp = req.send().await.map_err(|e| GoogleApiError {
                status: None,
                message: format!("Multipart upload request failed: {e}"),
                raw_body: None,
            })?;

            let status = resp.status().as_u16();
            if status == 401 && attempt == 0 {
                if let Ok(Some(_)) = self.auth.refresh().await {
                    attempt += 1;
                    continue;
                }
            }

            return read_json_response(&method, resp).await;
        }
    }

    pub async fn request_media_upload(
        &self,
        method: Method,
        url: &str,
        query: &[(&str, String)],
        media_mime: &str,
        media_bytes: &[u8],
    ) -> ApiResult<Value> {
        let mut attempt = 0;
        loop {
            let token = self.access_token().await?;
            let mut req = self
                .http
                .request(method.clone(), url)
                .bearer_auth(&token)
                .header(reqwest::header::CONTENT_TYPE, media_mime)
                .body(media_bytes.to_vec());
            if !query.is_empty() {
                req = req.query(query);
            }
            let resp = req.send().await.map_err(|e| GoogleApiError {
                status: None,
                message: format!("Media upload request failed: {e}"),
                raw_body: None,
            })?;

            let status = resp.status().as_u16();
            if status == 401 && attempt == 0 {
                if let Ok(Some(_)) = self.auth.refresh().await {
                    attempt += 1;
                    continue;
                }
            }

            return read_json_response(&method, resp).await;
        }
    }
}

pub fn url_encode_segment(segment: &str) -> String {
    url::form_urlencoded::byte_serialize(segment.as_bytes()).collect()
}

/// Reads a JSON API response, never mistaking a broken body for an empty one.
///
/// An empty body is only valid for writes (e.g. `204 No Content` on deletes),
/// where it yields `Value::Null`.
async fn read_json_response(method: &Method, resp: reqwest::Response) -> ApiResult<Value> {
    let status = resp.status().as_u16();
    let body = resp.text().await;
    if !(200..300).contains(&status) {
        // The HTTP status is what matters here, even if the body was cut short.
        return Err(parse_google_error(status, &body.unwrap_or_default()));
    }

    let is_read = method == Method::GET;
    let text = body.map_err(|e| GoogleApiError {
        status: Some(status),
        message: format!(
            "The connection was interrupted while reading the Google API response: {e}.{}",
            if is_read {
                ""
            } else {
                " The change may have been applied: check before retrying."
            }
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
