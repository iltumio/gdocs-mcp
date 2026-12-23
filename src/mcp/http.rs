use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use rand::RngCore;
use serde_json::{Value, json};

use crate::auth::{AuthProvider, RemoteTokenProvider, check_allowed_domain};
use crate::google::GoogleClients;
use crate::mcp::download_proxy::DownloadProxy;
use crate::mcp::landing_page::render_landing_page;
use crate::mcp::oauth_proxy::{
    OAuthProxy, authorize_handler, callback_handler, register_client_handler, token_handler,
};
use crate::mcp::{JsonRpcRequest, ToolContext, ToolRegistry, handle_rpc_request};

pub struct HttpServerState {
    pub registry: Arc<ToolRegistry>,
    pub http: reqwest::Client,
    pub oauth_proxy: Arc<OAuthProxy>,
    pub download_proxy: Arc<DownloadProxy>,
    pub allowed_domains: Vec<String>,
    pub stateless: bool,
    pub sessions: Mutex<HashSet<String>>,
}

pub fn build_remote_router(state: Arc<HttpServerState>) -> Router {
    let proxy = state.oauth_proxy.clone();

    let oauth_routes = Router::new()
        .route("/register", post(register_client_handler))
        .route("/authorize", get(authorize_handler))
        .route("/callback", get(callback_handler))
        .route("/token", post(token_handler))
        .with_state(proxy);

    Router::new()
        .route("/", get(landing_handler))
        .route(
            "/.well-known/oauth-authorization-server",
            get(well_known_as_handler),
        )
        .route(
            "/.well-known/oauth-protected-resource",
            get(well_known_pr_handler),
        )
        .route("/download/{token}", get(download_handler))
        .route("/mcp", post(mcp_post_handler).delete(mcp_delete_handler))
        .with_state(state)
        .merge(oauth_routes)
}

async fn landing_handler(
    State(st): State<Arc<HttpServerState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    render_landing_page(&headers, &st.oauth_proxy.base_url, st.registry.len())
}

async fn well_known_as_handler(State(st): State<Arc<HttpServerState>>) -> Json<Value> {
    Json(st.oauth_proxy.authorization_server_metadata())
}

async fn well_known_pr_handler(State(st): State<Arc<HttpServerState>>) -> Json<Value> {
    Json(st.oauth_proxy.protected_resource_metadata())
}

async fn download_handler(
    State(st): State<Arc<HttpServerState>>,
    Path(token): Path<String>,
) -> Response {
    st.download_proxy.handle_download(&st.http, &token).await
}

async fn mcp_delete_handler(
    State(st): State<Arc<HttpServerState>>,
    headers: HeaderMap,
) -> StatusCode {
    if let Some(sid) = headers.get("mcp-session-id").and_then(|v| v.to_str().ok()) {
        st.sessions.lock().unwrap().remove(sid);
    }
    StatusCode::OK
}

fn unauthorized_response(base_url: &str) -> Response {
    let mut resp = (
        StatusCode::UNAUTHORIZED,
        Json(json!({ "error": "unauthorized" })),
    )
        .into_response();
    let www_auth = format!(
        "Bearer resource_metadata=\"{base_url}/.well-known/oauth-protected-resource\""
    );
    if let Ok(v) = HeaderValue::from_str(&www_auth) {
        resp.headers_mut().insert(header::WWW_AUTHENTICATE, v);
    }
    resp
}

async fn mcp_post_handler(
    State(st): State<Arc<HttpServerState>>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Response {
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));

    let Some(token) = bearer else {
        return unauthorized_response(&st.oauth_proxy.base_url);
    };

    let Some(upstream) = st.oauth_proxy.load_upstream_tokens(token) else {
        return unauthorized_response(&st.oauth_proxy.base_url);
    };

    if !check_allowed_domain(upstream.id_token.as_deref(), &st.allowed_domains) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": "forbidden",
                "message": "Your Google account domain is not allowed on this server."
            })),
        )
            .into_response();
    }

    let req: JsonRpcRequest = match serde_json::from_value(payload) {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": { "code": -32700, "message": format!("Parse error: {e}") }
                })),
            )
                .into_response();
        }
    };

    let is_initialize = req.method == "initialize";
    let mut new_session_id: Option<String> = None;

    if !st.stateless {
        if is_initialize {
            let mut b = [0u8; 16];
            rand::thread_rng().fill_bytes(&mut b);
            let sid = hex::encode(b);
            st.sessions.lock().unwrap().insert(sid.clone());
            new_session_id = Some(sid);
        } else if let Some(sid) = headers.get("mcp-session-id").and_then(|v| v.to_str().ok()) {
            if !st.sessions.lock().unwrap().contains(sid) {
                return (
                    StatusCode::NOT_FOUND,
                    Json(json!({ "error": "Session not found" })),
                )
                    .into_response();
            }
        }
    }

    let remote_auth = RemoteTokenProvider::new(
        st.http.clone(),
        st.oauth_proxy.secrets.client_id.clone(),
        st.oauth_proxy.secrets.client_secret.clone(),
        upstream.access_token,
        upstream.refresh_token,
    );
    let google = GoogleClients::new(st.http.clone(), Arc::new(AuthProvider::Remote(remote_auth)));
    let ctx = ToolContext {
        google,
        is_remote: true,
        base_url: Some(st.oauth_proxy.base_url.clone()),
        download_proxy: st.download_proxy.clone(),
    };

    match handle_rpc_request(&st.registry, Some(ctx), req).await {
        Some(resp) => {
            let mut http_resp = Json(resp).into_response();
            if let Some(sid) = new_session_id
                && let Ok(v) = HeaderValue::from_str(&sid)
            {
                http_resp.headers_mut().insert("mcp-session-id", v);
            }
            http_resp
        }
        None => StatusCode::ACCEPTED.into_response(),
    }
}

pub async fn run_http_server(state: Arc<HttpServerState>, port: u16) -> std::io::Result<()> {
    let app = build_remote_router(state.clone());
    let addr = format!("0.0.0.0:{port}");
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    tracing::info!(
        "MCP Server running at {}/mcp",
        state.oauth_proxy.base_url
    );
    axum::serve(listener, app).await
}
