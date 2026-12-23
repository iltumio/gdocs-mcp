use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use axum::Json;
use axum::extract::{Form, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::auth::{ClientSecrets, REMOTE_SCOPES, exchange_code_for_tokens};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpstreamTokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_in: Option<i64>,
    pub id_token: Option<String>,
    pub scope: Option<String>,
}

#[derive(Debug, Clone)]
struct PendingAuthTransaction {
    client_id: String,
    client_redirect_uri: String,
    client_state: Option<String>,
    code_challenge: String,
    created_at: Instant,
}

#[derive(Debug, Clone)]
struct IssuedAuthCode {
    client_id: String,
    redirect_uri: String,
    code_challenge: String,
    upstream: UpstreamTokens,
    expires_at: Instant,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredSwappedToken {
    encrypted_payload: String,
    /// Unix time in seconds, so it still means something after a restart.
    expires_at: u64,
}

/// Issued tokens by SHA-256 of the token: whoever reads the store cannot use them.
type TokenMap = HashMap<String, StoredSwappedToken>;

fn token_key(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Replaces the file in one step, so a crash cannot leave half of it.
fn save_token_map(path: &Path, tokens: &TokenMap) -> std::io::Result<()> {
    use std::io::Write;
    let tmp = path.with_extension("tmp");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    file.write_all(&serde_json::to_vec(tokens)?)?;
    file.sync_all()?;
    std::fs::rename(&tmp, path)
}

/// A client registration. It travels encrypted inside the `client_id` itself, so
/// it needs no storage and survives restarts when `TOKEN_ENCRYPTION_KEY` is set.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct RegisteredClient {
    redirect_uris: Vec<String>,
}

const CLIENT_ID_PREFIX: &str = "mcp_";

fn is_loopback(url: &url::Url) -> bool {
    url.scheme() == "http" && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
}

/// Exact match, except that loopback redirects may use any port (RFC 8252 §7.3).
fn redirect_matches(registered: &str, requested: &str) -> bool {
    if registered == requested {
        return true;
    }
    let (Ok(mut a), Ok(mut b)) = (url::Url::parse(registered), url::Url::parse(requested)) else {
        return false;
    };
    if !is_loopback(&a) || !is_loopback(&b) {
        return false;
    }
    a.set_port(None).is_ok() && b.set_port(None).is_ok() && a == b
}

/// Pure-Rust MCP OAuth 2.1 Proxy matching upstream FastMCP OAuthProxy + offline access.
pub struct OAuthProxy {
    pub http: reqwest::Client,
    pub base_url: String,
    pub secrets: ClientSecrets,
    pub access_token_ttl: Duration,
    encryption_key: [u8; 32],
    transactions: Mutex<HashMap<String, PendingAuthTransaction>>,
    auth_codes: Mutex<HashMap<String, IssuedAuthCode>>,
    tokens: Mutex<TokenMap>,
    token_store: Option<PathBuf>,
}

impl OAuthProxy {
    pub fn new(
        http: reqwest::Client,
        base_url: String,
        secrets: ClientSecrets,
        encryption_key_env: Option<String>,
    ) -> Self {
        let mut encryption_key = [0u8; 32];
        if let Some(ref k) = encryption_key_env
            && !k.is_empty()
        {
            let hash = Sha256::digest(k.as_bytes());
            encryption_key.copy_from_slice(&hash);
        } else {
            rand::thread_rng().fill_bytes(&mut encryption_key);
        }

        let base_trimmed = base_url.trim_end_matches('/').to_string();

        Self {
            http,
            base_url: base_trimmed,
            secrets,
            access_token_ttl: Duration::from_secs(2_592_000), // 30 days
            encryption_key,
            transactions: Mutex::new(HashMap::new()),
            auth_codes: Mutex::new(HashMap::new()),
            tokens: Mutex::new(HashMap::new()),
            token_store: None,
        }
    }

    /// Keeps issued tokens in a file, so users stay signed in across restarts.
    /// Needs a stable encryption key, and one server process per file.
    pub fn use_token_store(&mut self, path: PathBuf) -> std::io::Result<()> {
        let mut tokens: TokenMap = match std::fs::read(&path) {
            Ok(data) => serde_json::from_slice(&data)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if let Some(dir) = path.parent() {
                    std::fs::create_dir_all(dir)?;
                }
                TokenMap::new()
            }
            Err(e) => return Err(e),
        };
        let now = unix_now();
        tokens.retain(|_, t| t.expires_at > now);
        // Report an unwritable location now, not at the first sign-in.
        save_token_map(&path, &tokens)?;
        self.tokens = Mutex::new(tokens);
        self.token_store = Some(path);
        Ok(())
    }

    pub fn authorization_server_metadata(&self) -> Value {
        json!({
            "issuer": self.base_url,
            "authorization_endpoint": format!("{}/authorize", self.base_url),
            "token_endpoint": format!("{}/token", self.base_url),
            "registration_endpoint": format!("{}/register", self.base_url),
            "response_types_supported": ["code"],
            "grant_types_supported": ["authorization_code", "refresh_token"],
            "token_endpoint_auth_methods_supported": ["none", "client_secret_post"],
            "code_challenge_methods_supported": ["S256"],
            "scopes_supported": REMOTE_SCOPES,
        })
    }

    pub fn protected_resource_metadata(&self) -> Value {
        json!({
            "resource": self.base_url,
            "authorization_servers": [self.base_url],
            "scopes_supported": REMOTE_SCOPES,
            "bearer_methods_supported": ["header"],
        })
    }

    /// Whether authorization codes may be sent to `uri`. Works on the parsed URL:
    /// a string prefix would let `http://localhost:x@evil.example/` through.
    fn is_redirect_allowed(&self, uri: &str) -> bool {
        let Ok(url) = url::Url::parse(uri) else {
            return false;
        };
        if !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
            || url.cannot_be_a_base()
        {
            return false;
        }
        match url.scheme() {
            "cursor" | "claude" => return true,
            "https"
                if matches!(url.host_str(), Some("claude.ai" | "claude.com"))
                    && url.port().is_none() =>
            {
                return true;
            }
            _ if is_loopback(&url) => return true,
            _ => {}
        }
        url::Url::parse(&format!("{}/", self.base_url)).is_ok_and(|base| {
            matches!(url.scheme(), "http" | "https")
                && url.origin() == base.origin()
                && url.path().starts_with(base.path())
        })
    }

    fn issue_client_id(&self, client: &RegisteredClient) -> Option<String> {
        Some(format!("{CLIENT_ID_PREFIX}{}", self.encrypt_json(client)?))
    }

    fn load_client(&self, client_id: &str) -> Option<RegisteredClient> {
        self.decrypt_json(client_id.strip_prefix(CLIENT_ID_PREFIX)?)
    }

    fn encrypt_json<T: Serialize>(&self, val: &T) -> Option<String> {
        let json = serde_json::to_vec(val).ok()?;
        let cipher = Aes256Gcm::new_from_slice(&self.encryption_key).ok()?;
        let mut iv = [0u8; 12];
        rand::thread_rng().fill_bytes(&mut iv);
        let ct = cipher.encrypt(Nonce::from_slice(&iv), json.as_ref()).ok()?;
        Some(format!("{}{}", hex::encode(iv), hex::encode(ct)))
    }

    fn decrypt_json<T: for<'de> Deserialize<'de>>(&self, blob: &str) -> Option<T> {
        let bytes = hex::decode(blob).ok()?;
        let (iv, ct) = bytes.split_at_checked(12)?;
        let cipher = Aes256Gcm::new_from_slice(&self.encryption_key).ok()?;
        let pt = cipher.decrypt(Nonce::from_slice(iv), ct).ok()?;
        serde_json::from_slice(&pt).ok()
    }

    pub fn load_upstream_tokens(&self, bearer_token: &str) -> Option<UpstreamTokens> {
        let guard = self.tokens.lock().unwrap();
        let entry = guard.get(&token_key(bearer_token))?;
        if entry.expires_at <= unix_now() {
            return None;
        }
        self.decrypt_json(&entry.encrypted_payload)
    }

    fn issue_swapped_token(&self, upstream: &UpstreamTokens) -> String {
        let mut bytes = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut bytes);
        let token = URL_SAFE_NO_PAD.encode(bytes);
        if let Some(encrypted_payload) = self.encrypt_json(upstream) {
            let mut guard = self.tokens.lock().unwrap();
            let now = unix_now();
            guard.retain(|_, v| v.expires_at > now);
            guard.insert(
                token_key(&token),
                StoredSwappedToken {
                    encrypted_payload,
                    expires_at: now + self.access_token_ttl.as_secs(),
                },
            );
            if let Some(path) = &self.token_store
                && let Err(e) = save_token_map(path, &guard)
            {
                tracing::error!("Failed to save tokens to {}: {e}", path.display());
            }
        }
        token
    }

    pub fn build_upstream_authorize_url(&self, upstream_state: &str) -> String {
        let callback_uri = format!("{}/callback", self.base_url);
        let mut url = url::Url::parse("https://accounts.google.com/o/oauth2/v2/auth").unwrap();
        url.query_pairs_mut()
            .append_pair("client_id", &self.secrets.client_id)
            .append_pair("redirect_uri", &callback_uri)
            .append_pair("response_type", "code")
            .append_pair("scope", &REMOTE_SCOPES.join(" "))
            .append_pair("state", upstream_state)
            // Always request offline access + consent so Google issues a refresh_token
            .append_pair("access_type", "offline")
            .append_pair("prompt", "consent");
        url.to_string()
    }
}

#[derive(Debug, Deserialize)]
pub struct RegisterClientRequest {
    pub client_name: Option<String>,
    pub redirect_uris: Vec<String>,
}

pub async fn register_client_handler(
    State(proxy): State<std::sync::Arc<OAuthProxy>>,
    Json(body): Json<RegisterClientRequest>,
) -> Response {
    if body.redirect_uris.is_empty()
        || !body
            .redirect_uris
            .iter()
            .all(|u| proxy.is_redirect_allowed(u))
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid_redirect_uri" })),
        )
            .into_response();
    }

    let Some(client_id) = proxy.issue_client_id(&RegisteredClient {
        redirect_uris: body.redirect_uris.clone(),
    }) else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "server_error" })),
        )
            .into_response();
    };

    (
        StatusCode::CREATED,
        Json(json!({
            "client_id": client_id,
            "client_name": body.client_name.unwrap_or_else(|| "MCP Client".to_string()),
            "redirect_uris": body.redirect_uris,
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "token_endpoint_auth_method": "none"
        })),
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
pub struct AuthorizeQuery {
    pub client_id: String,
    pub redirect_uri: String,
    pub state: Option<String>,
    pub code_challenge: Option<String>,
    pub code_challenge_method: Option<String>,
}

pub async fn authorize_handler(
    State(proxy): State<std::sync::Arc<OAuthProxy>>,
    Query(q): Query<AuthorizeQuery>,
) -> Response {
    // None of these errors may redirect: the redirect URI is not trusted yet.
    let Some(client) = proxy.load_client(&q.client_id) else {
        return (
            StatusCode::BAD_REQUEST,
            "Unknown client_id. Register the client again.",
        )
            .into_response();
    };
    if !proxy.is_redirect_allowed(&q.redirect_uri)
        || !client
            .redirect_uris
            .iter()
            .any(|registered| redirect_matches(registered, &q.redirect_uri))
    {
        return (StatusCode::BAD_REQUEST, "Redirect URI not allowed").into_response();
    }
    let code_challenge = match (q.code_challenge, q.code_challenge_method.as_deref()) {
        (Some(challenge), Some("S256")) if !challenge.is_empty() => challenge,
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                "PKCE is required: send code_challenge with code_challenge_method=S256",
            )
                .into_response();
        }
    };

    let mut state_bytes = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut state_bytes);
    let upstream_state = hex::encode(state_bytes);

    {
        let mut guard = proxy.transactions.lock().unwrap();
        let now = Instant::now();
        guard.retain(|_, v| now.duration_since(v.created_at) < Duration::from_secs(600));
        guard.insert(
            upstream_state.clone(),
            PendingAuthTransaction {
                client_id: q.client_id,
                client_redirect_uri: q.redirect_uri,
                client_state: q.state,
                code_challenge,
                created_at: now,
            },
        );
    }

    let redirect_url = proxy.build_upstream_authorize_url(&upstream_state);
    Redirect::temporary(&redirect_url).into_response()
}

#[derive(Debug, Deserialize)]
pub struct UpstreamCallbackQuery {
    pub code: Option<String>,
    pub state: Option<String>,
    pub error: Option<String>,
}

pub async fn callback_handler(
    State(proxy): State<std::sync::Arc<OAuthProxy>>,
    Query(q): Query<UpstreamCallbackQuery>,
) -> Response {
    let Some(upstream_state) = q.state else {
        return (StatusCode::BAD_REQUEST, "Missing state").into_response();
    };

    let txn = { proxy.transactions.lock().unwrap().remove(&upstream_state) };
    let Some(txn) = txn else {
        return (StatusCode::BAD_REQUEST, "Invalid or expired OAuth state").into_response();
    };

    let Ok(mut client_redirect) = url::Url::parse(&txn.client_redirect_uri) else {
        return (StatusCode::BAD_REQUEST, "Invalid client redirect URI").into_response();
    };

    if let Some(err) = q.error {
        client_redirect.query_pairs_mut().append_pair("error", &err);
        if let Some(st) = txn.client_state {
            client_redirect.query_pairs_mut().append_pair("state", &st);
        }
        return Redirect::temporary(client_redirect.as_str()).into_response();
    }

    let Some(upstream_code) = q.code else {
        return (StatusCode::BAD_REQUEST, "Missing authorization code").into_response();
    };

    let callback_uri = format!("{}/callback", proxy.base_url);
    let token_res =
        match exchange_code_for_tokens(&proxy.http, &proxy.secrets, &upstream_code, &callback_uri)
            .await
        {
            Ok(t) => t,
            Err(e) => {
                return (
                    StatusCode::BAD_GATEWAY,
                    format!("Upstream Google token exchange failed: {e}"),
                )
                    .into_response();
            }
        };

    let Some(access_token) = token_res.access_token else {
        return (StatusCode::BAD_GATEWAY, "Upstream returned no access_token").into_response();
    };

    let mut code_bytes = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut code_bytes);
    let mcp_code = URL_SAFE_NO_PAD.encode(code_bytes);

    {
        let mut guard = proxy.auth_codes.lock().unwrap();
        let now = Instant::now();
        guard.retain(|_, v| v.expires_at > now);
        guard.insert(
            mcp_code.clone(),
            IssuedAuthCode {
                client_id: txn.client_id,
                redirect_uri: txn.client_redirect_uri,
                code_challenge: txn.code_challenge,
                upstream: UpstreamTokens {
                    access_token,
                    refresh_token: token_res.refresh_token,
                    expires_in: token_res.expires_in,
                    id_token: token_res.id_token,
                    scope: token_res.scope,
                },
                expires_at: now + Duration::from_secs(300),
            },
        );
    }

    client_redirect
        .query_pairs_mut()
        .append_pair("code", &mcp_code);
    if let Some(st) = txn.client_state {
        client_redirect.query_pairs_mut().append_pair("state", &st);
    }
    Redirect::temporary(client_redirect.as_str()).into_response()
}

#[derive(Debug, Deserialize)]
pub struct TokenRequestForm {
    pub grant_type: String,
    pub code: Option<String>,
    pub redirect_uri: Option<String>,
    pub client_id: Option<String>,
    pub code_verifier: Option<String>,
    pub refresh_token: Option<String>,
}

/// PKCE check, S256 only.
fn verify_pkce(challenge: &str, verifier: Option<&str>) -> bool {
    verifier.is_some_and(|v| URL_SAFE_NO_PAD.encode(Sha256::digest(v.as_bytes())) == challenge)
}

pub async fn token_handler(
    State(proxy): State<std::sync::Arc<OAuthProxy>>,
    Form(form): Form<TokenRequestForm>,
) -> Response {
    match form.grant_type.as_str() {
        "authorization_code" => {
            let Some(code) = form.code else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(
                        json!({ "error": "invalid_request", "error_description": "Missing code" }),
                    ),
                )
                    .into_response();
            };

            let entry = { proxy.auth_codes.lock().unwrap().remove(&code) };
            let Some(entry) = entry else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "invalid_grant" })),
                )
                    .into_response();
            };

            if entry.expires_at < Instant::now() {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "invalid_grant", "error_description": "Code expired" })),
                )
                    .into_response();
            }

            if let Some(ref cid) = form.client_id
                && cid != &entry.client_id
            {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "invalid_client" })),
                )
                    .into_response();
            }

            if let Some(ref ru) = form.redirect_uri
                && ru != &entry.redirect_uri
            {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "invalid_grant", "error_description": "Redirect URI mismatch" })),
                )
                    .into_response();
            }

            if !verify_pkce(&entry.code_challenge, form.code_verifier.as_deref()) {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "invalid_grant", "error_description": "PKCE verification failed" })),
                )
                    .into_response();
            }

            let swapped_access = proxy.issue_swapped_token(&entry.upstream);
            let swapped_refresh = proxy.issue_swapped_token(&entry.upstream);
            Json(json!({
                "access_token": swapped_access,
                "token_type": "Bearer",
                "expires_in": proxy.access_token_ttl.as_secs(),
                "refresh_token": swapped_refresh,
                "scope": entry.upstream.scope.unwrap_or_else(|| REMOTE_SCOPES.join(" "))
            }))
            .into_response()
        }
        "refresh_token" => {
            let Some(rt) = form.refresh_token else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "invalid_request" })),
                )
                    .into_response();
            };
            let Some(upstream) = proxy.load_upstream_tokens(&rt) else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "invalid_grant" })),
                )
                    .into_response();
            };
            let swapped_access = proxy.issue_swapped_token(&upstream);
            Json(json!({
                "access_token": swapped_access,
                "token_type": "Bearer",
                "expires_in": proxy.access_token_ttl.as_secs(),
                "refresh_token": rt,
                "scope": upstream.scope.unwrap_or_else(|| REMOTE_SCOPES.join(" "))
            }))
            .into_response()
        }
        _ => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "unsupported_grant_type" })),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proxy(key: Option<&str>) -> OAuthProxy {
        OAuthProxy::new(
            reqwest::Client::new(),
            "https://mcp.example.com/app/".to_string(),
            ClientSecrets {
                client_id: "cid".to_string(),
                client_secret: "csec".to_string(),
            },
            key.map(ToString::to_string),
        )
    }

    #[test]
    fn redirect_allowlist_checks_the_real_host() {
        let proxy = proxy(None);
        for ok in [
            "http://localhost:1234/cb",
            "http://127.0.0.1:1/cb",
            "http://[::1]:8080/cb",
            "https://claude.ai/api/mcp/auth_callback",
            "https://claude.com/api/mcp/auth_callback",
            "cursor://anysphere.cursor-retrieval/oauth/callback",
            "claude://oauth/callback",
            "https://mcp.example.com/app/cb",
        ] {
            assert!(proxy.is_redirect_allowed(ok), "{ok}");
        }
        for bad in [
            "http://localhost:x@evil.example/cb",
            "http://localhost:80@evil.example/cb",
            "http://user@localhost:80/cb",
            "http://localhost.evil.example/cb",
            "https://claude.ai@evil.example/cb",
            "https://claude.ai.evil.example/cb",
            "https://claude.ai:8443/cb",
            "http://claude.ai/cb",
            "https://mcp.example.com/other",
            "https://mcp.example.com/app/../other",
            "https://mcp.example.com:444/app/cb",
            "https://evil.example/https://claude.ai/",
            "http://localhost:1234/cb#frag",
            "claude:opaque",
            "javascript:alert(1)",
            "/relative",
            "",
        ] {
            assert!(!proxy.is_redirect_allowed(bad), "{bad}");
        }
    }

    #[test]
    fn registered_redirects_match_exactly_except_loopback_port() {
        let m = redirect_matches;
        assert!(m("https://claude.ai/cb", "https://claude.ai/cb"));
        assert!(!m("https://claude.ai/cb", "https://claude.ai/other"));
        assert!(m("http://localhost:1/cb", "http://localhost:2/cb"));
        assert!(!m("http://localhost:1/cb", "http://localhost:2/other"));
        assert!(!m("http://localhost:1/cb", "http://127.0.0.1:1/cb"));
    }

    #[test]
    fn client_ids_survive_restarts_and_cannot_be_forged() {
        let client = RegisteredClient {
            redirect_uris: vec!["https://claude.ai/cb".to_string()],
        };
        let id = proxy(Some("k")).issue_client_id(&client).unwrap();
        assert_eq!(
            proxy(Some("k")).load_client(&id).unwrap().redirect_uris,
            client.redirect_uris
        );
        assert!(proxy(Some("other")).load_client(&id).is_none());
        for forged in ["", "mcp_", "mcp_00", "mcp_€€€€€€€€€€€€€€€€€€€€", "abc"]
        {
            assert!(proxy(Some("k")).load_client(forged).is_none(), "{forged}");
        }
    }

    #[test]
    fn tokens_survive_restarts_encrypted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/tokens.json");
        let start = |key| {
            let mut proxy = proxy(Some(key));
            proxy.use_token_store(path.clone()).unwrap();
            proxy
        };
        let upstream = UpstreamTokens {
            access_token: "google-access".to_string(),
            refresh_token: Some("google-refresh".to_string()),
            expires_in: None,
            id_token: None,
            scope: None,
        };

        let token = start("k").issue_swapped_token(&upstream);
        let loaded = start("k").load_upstream_tokens(&token).unwrap();
        assert_eq!(loaded.refresh_token.as_deref(), Some("google-refresh"));
        assert!(start("k").load_upstream_tokens("other").is_none());
        assert!(start("wrong").load_upstream_tokens(&token).is_none());

        let stored = std::fs::read_to_string(&path).unwrap();
        for secret in [token.as_str(), "google-access", "google-refresh"] {
            assert!(!stored.contains(secret));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        // Expired tokens are refused, and dropped at the next start.
        let expired = OAuthProxy {
            access_token_ttl: Duration::ZERO,
            ..start("k")
        };
        let old = expired.issue_swapped_token(&upstream);
        assert!(expired.load_upstream_tokens(&old).is_none());
        assert_eq!(start("k").tokens.lock().unwrap().len(), 1);

        // A damaged file is reported, never overwritten.
        std::fs::write(&path, "{broken").unwrap();
        assert!(proxy(Some("k")).use_token_store(path.clone()).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{broken");
    }

    #[test]
    fn pkce_verifier_is_mandatory() {
        // Test vector from RFC 7636, appendix B.
        let challenge = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert!(verify_pkce(challenge, Some(verifier)));
        assert!(!verify_pkce(challenge, Some(challenge)));
        assert!(!verify_pkce(challenge, None));
    }

    #[test]
    fn upstream_authorize_url_includes_offline_and_consent() {
        let proxy = OAuthProxy::new(
            reqwest::Client::new(),
            "https://mcp.example.com".to_string(),
            ClientSecrets {
                client_id: "cid".to_string(),
                client_secret: "csec".to_string(),
            },
            None,
        );
        let url = proxy.build_upstream_authorize_url("state123");
        let parsed = url::Url::parse(&url).unwrap();
        let params: HashMap<_, _> = parsed.query_pairs().into_owned().collect();
        assert_eq!(
            params.get("access_type").map(String::as_str),
            Some("offline")
        );
        assert_eq!(params.get("prompt").map(String::as_str), Some("consent"));
        assert_eq!(params.get("state").map(String::as_str), Some("state123"));
    }
}
