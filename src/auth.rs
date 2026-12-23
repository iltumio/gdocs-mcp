use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::Html;
use axum::routing::get;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::RngCore;
use rsa::pkcs8::DecodePrivateKey;
use rsa::sha2::Sha256;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, oneshot};

use crate::error::{ToolError, ToolResult};

pub const LOCAL_SCOPES: &[&str] = &[
    "https://www.googleapis.com/auth/documents",
    "https://www.googleapis.com/auth/drive",
    "https://www.googleapis.com/auth/spreadsheets",
    "https://www.googleapis.com/auth/script.external_request",
    "https://www.googleapis.com/auth/script.projects",
    "https://www.googleapis.com/auth/gmail.modify",
    "https://www.googleapis.com/auth/calendar.events",
];

pub const REMOTE_SCOPES: &[&str] = &[
    "openid",
    "email",
    "https://www.googleapis.com/auth/documents",
    "https://www.googleapis.com/auth/spreadsheets",
    "https://www.googleapis.com/auth/drive",
    "https://www.googleapis.com/auth/script.external_request",
    "https://www.googleapis.com/auth/gmail.modify",
    "https://www.googleapis.com/auth/calendar.events",
];

const GOOGLE_AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const GOOGLE_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct StoredTokenCredentials {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub access_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expiry_date: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct ClientSecrets {
    pub client_id: String,
    pub client_secret: String,
}

pub fn get_config_dir() -> ToolResult<PathBuf> {
    let base = match std::env::var("XDG_CONFIG_HOME") {
        Ok(val) if !val.is_empty() => PathBuf::from(val),
        _ => dirs::home_dir()
            .ok_or_else(|| ToolError::internal("Could not determine home directory"))?
            .join(".config"),
    };
    let base_dir = base.join("google-docs-mcp");
    if let Ok(profile) = std::env::var("GOOGLE_MCP_PROFILE")
        && !profile.is_empty()
    {
        if !profile
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(ToolError::user(
                "GOOGLE_MCP_PROFILE must contain only alphanumeric characters, hyphens, or underscores.",
            ));
        }
        return Ok(base_dir.join(profile));
    }
    Ok(base_dir)
}

pub fn get_token_path() -> ToolResult<PathBuf> {
    Ok(get_config_dir()?.join("token.json"))
}

pub fn default_credentials_path() -> PathBuf {
    if let Ok(p) = std::env::var("GOOGLE_CREDENTIALS_PATH")
        && !p.is_empty()
    {
        return PathBuf::from(p);
    }
    std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("credentials.json")
}

pub fn sanitize_stored_token_credentials(
    raw: &serde_json::Value,
) -> ToolResult<StoredTokenCredentials> {
    let obj = raw
        .as_object()
        .ok_or_else(|| ToolError::user("Invalid saved token format."))?;

    let str_field = |k: &str| {
        obj.get(k)
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    };

    let creds = StoredTokenCredentials {
        access_token: str_field("access_token"),
        refresh_token: str_field("refresh_token"),
        scope: str_field("scope"),
        token_type: str_field("token_type"),
        expiry_date: obj.get("expiry_date").and_then(|v| v.as_i64()),
    };

    if creds.refresh_token.is_none() && creds.access_token.is_none() {
        return Err(ToolError::user(
            "Saved token does not contain OAuth token credentials.",
        ));
    }

    Ok(creds)
}

pub fn create_stored_token_payload(
    creds: &StoredTokenCredentials,
) -> ToolResult<StoredTokenCredentials> {
    let raw = serde_json::json!({
        "refresh_token": creds.refresh_token,
    });
    sanitize_stored_token_credentials(&raw)
}

pub fn describe_missing_credentials(
    credentials_path: &Path,
    env_id: Option<&str>,
    env_secret: Option<&str>,
) -> String {
    let path_str = credentials_path.display();
    match (
        env_id.filter(|s| !s.is_empty()),
        env_secret.filter(|s| !s.is_empty()),
    ) {
        (Some(_), None) => format!(
            "GOOGLE_CLIENT_ID is set but GOOGLE_CLIENT_SECRET is not, so OAuth cannot start. \
             Set GOOGLE_CLIENT_SECRET as well, or remove GOOGLE_CLIENT_ID and place a \
             credentials.json file at {path_str} instead."
        ),
        (None, Some(_)) => format!(
            "GOOGLE_CLIENT_SECRET is set but GOOGLE_CLIENT_ID is not, so OAuth cannot start. \
             Set GOOGLE_CLIENT_ID as well, or remove GOOGLE_CLIENT_SECRET and place a \
             credentials.json file at {path_str} instead."
        ),
        _ => format!(
            "No OAuth credentials found. Either set GOOGLE_CLIENT_ID and GOOGLE_CLIENT_SECRET, \
             or download your OAuth client JSON from the Google Cloud Console and save it as {path_str}. \
             Then run `gdoc-mcp auth` to authorize."
        ),
    }
}

pub fn extract_client_secrets(
    keys: &serde_json::Value,
    credentials_path: &Path,
) -> ToolResult<ClientSecrets> {
    let path_str = credentials_path.display();
    let (section_name, key) = if let Some(v) = keys.get("installed").filter(|v| v.is_object()) {
        ("installed", v)
    } else if let Some(v) = keys.get("web").filter(|v| v.is_object()) {
        ("web", v)
    } else {
        let shape = keys
            .as_object()
            .map(|o| {
                let names: Vec<&str> = o.keys().take(5).map(|s| s.as_str()).collect();
                if names.is_empty() {
                    "no top-level keys".to_string()
                } else {
                    names.join(", ")
                }
            })
            .unwrap_or_else(|| "no top-level keys".to_string());
        return Err(ToolError::user(format!(
            "{path_str} has no \"installed\" or \"web\" section, so it is not an OAuth client \
             file (found: {shape}). Download an OAuth 2.0 Client ID of type \"Desktop app\" or \
             \"Web application\" from the Google Cloud Console; a service-account key will not work."
        )));
    };

    let client_id = key
        .get("client_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty());
    let client_secret = key
        .get("client_secret")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty());

    let mut missing = Vec::new();
    if client_id.is_none() {
        missing.push("client_id");
    }
    if client_secret.is_none() {
        missing.push("client_secret");
    }
    if !missing.is_empty() {
        return Err(ToolError::user(format!(
            "{path_str} is missing {} inside its \"{section_name}\" section. \
             Re-download the OAuth client JSON from the Google Cloud Console and save it unmodified.",
            missing.join(" and ")
        )));
    }

    Ok(ClientSecrets {
        client_id: client_id.unwrap().to_string(),
        client_secret: client_secret.unwrap().to_string(),
    })
}

pub async fn load_client_secrets() -> ToolResult<ClientSecrets> {
    let env_id = std::env::var("GOOGLE_CLIENT_ID").ok();
    let env_secret = std::env::var("GOOGLE_CLIENT_SECRET").ok();
    if let (Some(id), Some(secret)) = (
        env_id.as_deref().filter(|s| !s.is_empty()),
        env_secret.as_deref().filter(|s| !s.is_empty()),
    ) {
        return Ok(ClientSecrets {
            client_id: id.to_string(),
            client_secret: secret.to_string(),
        });
    }

    let creds_path = default_credentials_path();
    let content = match tokio::fs::read_to_string(&creds_path).await {
        Ok(c) => c,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(ToolError::user(describe_missing_credentials(
                &creds_path,
                env_id.as_deref(),
                env_secret.as_deref(),
            )));
        }
        Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
            return Err(ToolError::user(format!(
                "credentials.json exists at {} but is not readable (EACCES). \
                 Fix its permissions, or set GOOGLE_CLIENT_ID and GOOGLE_CLIENT_SECRET instead.",
                creds_path.display()
            )));
        }
        Err(err) => {
            return Err(ToolError::user(format!(
                "Failed to read credentials.json: {err}"
            )));
        }
    };

    let keys: serde_json::Value = serde_json::from_str(&content).map_err(|_| {
        ToolError::user(format!(
            "{} is not valid JSON. Re-download the OAuth client JSON from the \
             Google Cloud Console (APIs & Services -> Credentials -> your OAuth client -> Download JSON) \
             and save it unmodified.",
            creds_path.display()
        ))
    })?;

    extract_client_secrets(&keys, &creds_path)
}

pub async fn save_credentials(creds: &StoredTokenCredentials) -> ToolResult<()> {
    let config_dir = get_config_dir()?;
    tokio::fs::create_dir_all(&config_dir)
        .await
        .map_err(|e| ToolError::internal(format!("Failed to create config dir: {e}")))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&config_dir, std::fs::Permissions::from_mode(0o700));
    }

    let token_path = get_token_path()?;
    let payload = create_stored_token_payload(creds)?;
    let json = serde_json::to_string_pretty(&payload)
        .map_err(|e| ToolError::internal(format!("Failed to serialize token: {e}")))?;

    tokio::fs::write(&token_path, json)
        .await
        .map_err(|e| ToolError::internal(format!("Failed to write token file: {e}")))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&token_path, std::fs::Permissions::from_mode(0o600));
    }

    tracing::info!("Token stored to {}", token_path.display());
    Ok(())
}

/// Interactive OAuth 2.0 browser flow (used by `gdoc-mcp auth`).
pub async fn run_auth_flow() -> ToolResult<StoredTokenCredentials> {
    let secrets = load_client_secrets().await?;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| ToolError::internal(format!("Failed to bind OAuth callback server: {e}")))?;
    let port = listener
        .local_addr()
        .map_err(|e| ToolError::internal(format!("Failed to get local addr: {e}")))?
        .port();
    let redirect_uri = format!("http://localhost:{port}");

    let mut state_bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut state_bytes);
    let state = hex::encode(state_bytes);

    let mut auth_url = url::Url::parse(GOOGLE_AUTH_URL).unwrap();
    auth_url
        .query_pairs_mut()
        .append_pair("client_id", &secrets.client_id)
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("response_type", "code")
        .append_pair("scope", &LOCAL_SCOPES.join(" "))
        .append_pair("access_type", "offline")
        .append_pair("prompt", "consent")
        .append_pair("state", &state);

    tracing::info!("Authorize this app by visiting this url: {auth_url}");
    eprintln!("\nAuthorize this app by visiting this URL:\n\n{auth_url}\n");

    let (tx, rx) = oneshot::channel::<Result<String, String>>();
    let callback_state = Arc::new(CallbackState {
        expected_state: state,
        sender: Mutex::new(Some(tx)),
    });

    let app = Router::new()
        .route("/", get(oauth_callback_handler))
        .with_state(callback_state);

    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let server_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await;
    });

    let code = tokio::time::timeout(Duration::from_secs(300), rx)
        .await
        .map_err(|_| ToolError::user("OAuth authorization timed out after 5 minutes."))?
        .map_err(|_| ToolError::internal("OAuth callback channel closed unexpectedly."))?
        .map_err(ToolError::user)?;

    let _ = shutdown_tx.send(());
    let _ = server_handle.await;

    // Exchange code for tokens
    let http = crate::google::http_client();
    let token_res = exchange_code_for_tokens(&http, &secrets, &code, &redirect_uri).await?;

    if token_res.refresh_token.is_none() {
        return Err(ToolError::user(
            "Google returned no refresh token, so nothing was saved and the previous authorization \
             (with whatever scopes it had) is still in force. Revoke this app at \
             https://myaccount.google.com/permissions and run the auth flow again.",
        ));
    }

    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    let stored = StoredTokenCredentials {
        access_token: token_res.access_token,
        refresh_token: token_res.refresh_token,
        scope: token_res.scope.clone(),
        token_type: token_res.token_type,
        expiry_date: token_res.expires_in.map(|secs| now_ms + secs * 1000),
    };

    save_credentials(&stored).await?;
    tracing::info!(
        "Authentication successful! Granted scopes: {}",
        stored.scope.as_deref().unwrap_or("(not reported)")
    );
    Ok(stored)
}

struct CallbackState {
    expected_state: String,
    sender: Mutex<Option<oneshot::Sender<Result<String, String>>>>,
}

#[derive(Deserialize)]
struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

async fn oauth_callback_handler(
    State(st): State<Arc<CallbackState>>,
    Query(q): Query<CallbackQuery>,
) -> (StatusCode, Html<&'static str>) {
    if let Some(err) = q.error {
        if let Some(tx) = st.sender.lock().await.take() {
            let _ = tx.send(Err(format!("Authorization error: {err}")));
        }
        return (
            StatusCode::OK,
            Html("<h1>Authorization failed</h1><p>You can close this tab.</p>"),
        );
    }

    if q.state.as_deref() != Some(st.expected_state.as_str()) {
        return (
            StatusCode::BAD_REQUEST,
            Html("<h1>Invalid state parameter</h1><p>Possible CSRF attack. Please try again.</p>"),
        );
    }

    if let Some(code) = q.code {
        if let Some(tx) = st.sender.lock().await.take() {
            let _ = tx.send(Ok(code));
        }
        return (
            StatusCode::OK,
            Html("<h1>Authorization successful!</h1><p>You can close this tab.</p>"),
        );
    }

    (
        StatusCode::BAD_REQUEST,
        Html("<h1>Missing authorization code</h1>"),
    )
}

#[derive(Debug, Deserialize)]
pub struct GoogleTokenResponse {
    pub access_token: Option<String>,
    pub refresh_token: Option<String>,
    pub expires_in: Option<i64>,
    pub scope: Option<String>,
    pub token_type: Option<String>,
    pub id_token: Option<String>,
}

pub async fn exchange_code_for_tokens(
    http: &reqwest::Client,
    secrets: &ClientSecrets,
    code: &str,
    redirect_uri: &str,
) -> ToolResult<GoogleTokenResponse> {
    let resp = http
        .post(GOOGLE_TOKEN_URL)
        .form(&[
            ("code", code),
            ("client_id", secrets.client_id.as_str()),
            ("client_secret", secrets.client_secret.as_str()),
            ("redirect_uri", redirect_uri),
            ("grant_type", "authorization_code"),
        ])
        .send()
        .await
        .map_err(|e| ToolError::user(format!("Token exchange request failed: {e}")))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(ToolError::user(format!(
            "Token exchange failed ({status}): {body}"
        )));
    }

    resp.json::<GoogleTokenResponse>()
        .await
        .map_err(|e| ToolError::internal(format!("Failed to parse token response: {e}")))
}

pub async fn refresh_access_token(
    http: &reqwest::Client,
    token_url: &str,
    client_id: &str,
    client_secret: &str,
    refresh_token: &str,
) -> ToolResult<(String, Option<i64>)> {
    let resp = http
        .post(token_url)
        .form(&[
            ("client_id", client_id),
            ("client_secret", client_secret),
            ("refresh_token", refresh_token),
            ("grant_type", "refresh_token"),
        ])
        .send()
        .await
        .map_err(|e| ToolError::user(format!("OAuth token refresh failed: {e}")))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(ToolError::user(format!(
            "OAuth token refresh failed ({status}): {body}"
        )));
    }

    let parsed: GoogleTokenResponse = resp
        .json()
        .await
        .map_err(|e| ToolError::internal(format!("Failed to parse refresh response: {e}")))?;
    let access_token = parsed
        .access_token
        .ok_or_else(|| ToolError::user("Refresh response did not include an access_token."))?;
    Ok((access_token, parsed.expires_in))
}

// ---------------------------------------------------------------------------
// Service Account JWT (pure Rust RS256)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct ServiceAccountKey {
    client_email: String,
    private_key: String,
    token_uri: Option<String>,
}

pub async fn fetch_service_account_token(
    http: &reqwest::Client,
    key_path: &Path,
    impersonate_user: Option<&str>,
) -> ToolResult<(String, Option<i64>)> {
    let content = tokio::fs::read_to_string(key_path).await.map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            ToolError::user(
                "Service account key file not found. Please check the path in SERVICE_ACCOUNT_PATH.",
            )
        } else {
            ToolError::user(format!("Failed to read service account key: {e}"))
        }
    })?;

    let sa: ServiceAccountKey = serde_json::from_str(&content).map_err(|e| {
        ToolError::user(format!(
            "Failed to authorize using the service account. Ensure the key file is valid JSON: {e}"
        ))
    })?;

    let token_uri = sa.token_uri.as_deref().unwrap_or(GOOGLE_TOKEN_URL);
    let assertion = build_service_account_jwt(
        &sa.client_email,
        &sa.private_key,
        token_uri,
        LOCAL_SCOPES,
        impersonate_user,
    )?;

    let resp = http
        .post(token_uri)
        .form(&[
            ("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
            ("assertion", assertion.as_str()),
        ])
        .send()
        .await
        .map_err(|e| ToolError::user(format!("Service account token request failed: {e}")))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(ToolError::user(format!(
            "Service account authorization failed ({status}): {body}"
        )));
    }

    let parsed: GoogleTokenResponse = resp
        .json()
        .await
        .map_err(|e| ToolError::internal(format!("Failed to parse service account token: {e}")))?;

    let access_token = parsed
        .access_token
        .ok_or_else(|| ToolError::user("Service account token response missing access_token."))?;
    Ok((access_token, parsed.expires_in))
}

pub fn build_service_account_jwt(
    client_email: &str,
    private_key_pem: &str,
    audience: &str,
    scopes: &[&str],
    subject: Option<&str>,
) -> ToolResult<String> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let header = serde_json::json!({
        "alg": "RS256",
        "typ": "JWT",
    });
    let mut claims = serde_json::json!({
        "iss": client_email,
        "scope": scopes.join(" "),
        "aud": audience,
        "iat": now,
        "exp": now + 3600,
    });
    if let Some(sub) = subject.filter(|s| !s.is_empty()) {
        claims["sub"] = serde_json::Value::String(sub.to_string());
    }

    let header_b64 = URL_SAFE_NO_PAD.encode(header.to_string().as_bytes());
    let claims_b64 = URL_SAFE_NO_PAD.encode(claims.to_string().as_bytes());
    let signing_input = format!("{header_b64}.{claims_b64}");

    let private_key = rsa::PrivateKey::from_pkcs8_pem(private_key_pem).map_err(|e| {
        ToolError::user(format!(
            "Failed to parse service account private key PEM: {e}"
        ))
    })?;
    let signature = private_key
        .pkcs1v15_sign::<Sha256>(signing_input.as_bytes())
        .map_err(|e| {
            ToolError::user(format!("Failed to sign with the service account key: {e}"))
        })?;
    let sig_b64 = URL_SAFE_NO_PAD.encode(&signature);

    Ok(format!("{signing_input}.{sig_b64}"))
}

// ---------------------------------------------------------------------------
// TokenProvider trait + concrete providers (Local, Remote per-request, Static)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct CachedToken {
    access_token: String,
    expires_at: Instant,
}

#[derive(Debug)]
enum LocalAuthMode {
    ServiceAccount {
        key_path: PathBuf,
        impersonate_user: Option<String>,
    },
    OAuth2 {
        client_id: String,
        client_secret: String,
        refresh_token: Option<String>,
        initial_access_token: Option<String>,
    },
}

/// Manages local stdio authentication lazily, refreshing tokens automatically.
pub struct LocalTokenProvider {
    http: reqwest::Client,
    token_url: String,
    mode: Mutex<Option<LocalAuthMode>>,
    cached: Mutex<Option<CachedToken>>,
}

impl LocalTokenProvider {
    pub fn new(http: reqwest::Client) -> Self {
        Self {
            http,
            token_url: GOOGLE_TOKEN_URL.to_string(),
            mode: Mutex::new(None),
            cached: Mutex::new(None),
        }
    }

    async fn ensure_mode(&self) -> ToolResult<()> {
        let mut mode_guard = self.mode.lock().await;
        if mode_guard.is_some() {
            return Ok(());
        }

        if let Ok(sa_path) = std::env::var("SERVICE_ACCOUNT_PATH")
            && !sa_path.is_empty()
        {
            tracing::info!("Service account path detected. Using service account authentication.");
            let impersonate_user = std::env::var("GOOGLE_IMPERSONATE_USER")
                .ok()
                .filter(|s| !s.is_empty());
            *mode_guard = Some(LocalAuthMode::ServiceAccount {
                key_path: PathBuf::from(sa_path),
                impersonate_user,
            });
            return Ok(());
        }

        let token_path = get_token_path()?;
        let content = tokio::fs::read_to_string(&token_path).await.map_err(|_| {
            ToolError::user(format!(
                "No saved Google OAuth token found at {}. Run `gdoc-mcp auth` to complete the OAuth flow.",
                token_path.display()
            ))
        })?;
        let raw: serde_json::Value = serde_json::from_str(&content)
            .map_err(|_| ToolError::user("Invalid saved token JSON format."))?;
        let creds = sanitize_stored_token_credentials(&raw)?;
        let secrets = load_client_secrets().await?;

        *mode_guard = Some(LocalAuthMode::OAuth2 {
            client_id: secrets.client_id,
            client_secret: secrets.client_secret,
            refresh_token: creds.refresh_token,
            initial_access_token: creds.access_token,
        });
        Ok(())
    }

    pub async fn get_access_token(&self) -> ToolResult<String> {
        {
            let guard = self.cached.lock().await;
            if let Some(ref c) = *guard
                && c.expires_at > Instant::now() + Duration::from_secs(60)
            {
                return Ok(c.access_token.clone());
            }
        }

        self.refresh_now().await
    }

    pub async fn invalidate(&self) {
        let mut guard = self.cached.lock().await;
        *guard = None;
    }

    pub async fn refresh_now(&self) -> ToolResult<String> {
        self.ensure_mode().await?;
        let mode_guard = self.mode.lock().await;
        let mode = mode_guard.as_ref().unwrap();

        let (token, expires_in) = match mode {
            LocalAuthMode::ServiceAccount {
                key_path,
                impersonate_user,
            } => {
                fetch_service_account_token(&self.http, key_path, impersonate_user.as_deref())
                    .await?
            }
            LocalAuthMode::OAuth2 {
                client_id,
                client_secret,
                refresh_token,
                initial_access_token,
            } => {
                if let Some(rt) = refresh_token {
                    refresh_access_token(&self.http, &self.token_url, client_id, client_secret, rt)
                        .await?
                } else if let Some(at) = initial_access_token {
                    (at.clone(), Some(3600))
                } else {
                    return Err(ToolError::user(
                        "Saved token has neither refresh_token nor access_token. Run `gdoc-mcp auth`.",
                    ));
                }
            }
        };

        let ttl = expires_in.unwrap_or(3600).max(60) as u64;
        let mut cached = self.cached.lock().await;
        *cached = Some(CachedToken {
            access_token: token.clone(),
            expires_at: Instant::now() + Duration::from_secs(ttl),
        });
        Ok(token)
    }
}

/// Per-request OAuth token provider used in remote `httpStream` mode.
/// Automatically refreshes with `refresh_token` if a 401 is encountered.
pub struct RemoteTokenProvider {
    http: reqwest::Client,
    token_url: String,
    client_id: String,
    client_secret: String,
    refresh_token: Option<String>,
    access_token: Mutex<String>,
}

impl RemoteTokenProvider {
    pub fn new(
        http: reqwest::Client,
        client_id: String,
        client_secret: String,
        access_token: String,
        refresh_token: Option<String>,
    ) -> Self {
        Self {
            http,
            token_url: GOOGLE_TOKEN_URL.to_string(),
            client_id,
            client_secret,
            refresh_token,
            access_token: Mutex::new(access_token),
        }
    }

    pub async fn get_access_token(&self) -> ToolResult<String> {
        Ok(self.access_token.lock().await.clone())
    }

    pub async fn refresh_now(&self) -> ToolResult<String> {
        let rt = self.refresh_token.as_deref().ok_or_else(|| {
            ToolError::user(
                "Access token expired and no refresh token is available. Re-authenticate.",
            )
        })?;
        let (new_token, _) = refresh_access_token(
            &self.http,
            &self.token_url,
            &self.client_id,
            &self.client_secret,
            rt,
        )
        .await?;
        let mut guard = self.access_token.lock().await;
        *guard = new_token.clone();
        Ok(new_token)
    }
}

/// Static token provider for tests or direct access tokens.
pub struct StaticTokenProvider {
    token: String,
}

impl StaticTokenProvider {
    pub fn new(token: impl Into<String>) -> Self {
        Self {
            token: token.into(),
        }
    }
}

pub enum AuthProvider {
    Local(LocalTokenProvider),
    Remote(RemoteTokenProvider),
    Static(StaticTokenProvider),
}

impl AuthProvider {
    pub async fn access_token(&self) -> ToolResult<String> {
        match self {
            Self::Local(p) => p.get_access_token().await,
            Self::Remote(p) => p.get_access_token().await,
            Self::Static(p) => Ok(p.token.clone()),
        }
    }

    pub async fn refresh(&self) -> ToolResult<Option<String>> {
        match self {
            Self::Local(p) => {
                p.invalidate().await;
                Ok(Some(p.refresh_now().await?))
            }
            Self::Remote(p) => Ok(Some(p.refresh_now().await?)),
            Self::Static(_) => Ok(None),
        }
    }
}

/// Extracts Google Workspace hosted domain (`hd`) claim from a JWT ID token without verifying signature
/// (already received directly over TLS from Google's token endpoint).
pub fn check_allowed_domain(id_token: Option<&str>, allowed_domains: &[String]) -> bool {
    if allowed_domains.is_empty() {
        return true;
    }
    let Some(jwt) = id_token else {
        return false;
    };
    let Some(payload_b64) = jwt.split('.').nth(1) else {
        return false;
    };
    let Ok(bytes) = URL_SAFE_NO_PAD.decode(payload_b64) else {
        return false;
    };
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return false;
    };
    match val.get("hd").and_then(|v| v.as_str()) {
        Some(hd) => allowed_domains.iter().any(|d| d == hd),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_account_jwt_is_signed_with_the_key() {
        use rsa::{Generate, pkcs8::EncodePrivateKey};
        let key = rsa::PrivateKey::generate();
        let pem = key.to_pkcs8_pem(Default::default()).unwrap();
        let jwt =
            build_service_account_jwt("sa@x.y", &pem, "aud", &["a", "b"], Some("u@x.y")).unwrap();

        let (signed, signature) = jwt.rsplit_once('.').unwrap();
        let signature = URL_SAFE_NO_PAD.decode(signature).unwrap();
        key.to_public_key()
            .pkcs1v15_verify::<Sha256>(signed.as_bytes(), &signature)
            .unwrap();
        let claims = URL_SAFE_NO_PAD
            .decode(signed.split_once('.').unwrap().1)
            .unwrap();
        let claims: serde_json::Value = serde_json::from_slice(&claims).unwrap();
        assert_eq!(claims["iss"], "sa@x.y");
        assert_eq!(claims["sub"], "u@x.y");
        assert_eq!(claims["scope"], "a b");
        assert!(build_service_account_jwt("a", "not a key", "b", &[], None).is_err());
    }

    #[test]
    fn sanitize_tokens_filters_fields() {
        let raw = serde_json::json!({
            "refresh_token": "rt-123",
            "access_token": "at-456",
            "extra": "ignored",
            "expiry_date": 1700000000000i64
        });
        let creds = sanitize_stored_token_credentials(&raw).unwrap();
        assert_eq!(creds.refresh_token.as_deref(), Some("rt-123"));
        assert_eq!(creds.access_token.as_deref(), Some("at-456"));
        assert_eq!(creds.expiry_date, Some(1700000000000));

        let payload = create_stored_token_payload(&creds).unwrap();
        assert_eq!(payload.refresh_token.as_deref(), Some("rt-123"));
        assert!(payload.access_token.is_none());
    }

    #[test]
    fn extract_client_secrets_handles_installed_web_and_errors() {
        let path = Path::new("/tmp/credentials.json");
        let installed = serde_json::json!({
            "installed": { "client_id": "cid", "client_secret": "csec" }
        });
        let s = extract_client_secrets(&installed, path).unwrap();
        assert_eq!(s.client_id, "cid");
        assert_eq!(s.client_secret, "csec");

        let sa = serde_json::json!({ "type": "service_account", "project_id": "p" });
        let err = extract_client_secrets(&sa, path).unwrap_err().to_string();
        assert!(err.contains("no \"installed\" or \"web\" section"));
    }

    #[test]
    fn describe_missing_credentials_half_configured() {
        let path = Path::new("/tmp/credentials.json");
        let msg = describe_missing_credentials(path, Some("id"), None);
        assert!(msg.contains("GOOGLE_CLIENT_ID is set but GOOGLE_CLIENT_SECRET is not"));
        let msg2 = describe_missing_credentials(path, None, Some("sec"));
        assert!(msg2.contains("GOOGLE_CLIENT_SECRET is set but GOOGLE_CLIENT_ID is not"));
    }

    #[test]
    fn check_allowed_domain_parses_hd_claim() {
        let payload = URL_SAFE_NO_PAD.encode(r#"{"email":"a@scio.cz","hd":"scio.cz"}"#);
        let jwt = format!("hdr.{payload}.sig");
        assert!(check_allowed_domain(Some(&jwt), &["scio.cz".to_string()]));
        assert!(!check_allowed_domain(
            Some(&jwt),
            &["other.com".to_string()]
        ));
        assert!(check_allowed_domain(None, &[]));
        assert!(!check_allowed_domain(None, &["scio.cz".to_string()]));
    }
}
