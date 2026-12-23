use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gdoc_mcp::auth::{AuthProvider, ClientSecrets, LocalTokenProvider, run_auth_flow};
use gdoc_mcp::config::{allowed_domains, is_remote_mode, parse_stateless_flag, token_store};
use gdoc_mcp::google::{GoogleClients, http_client};
use gdoc_mcp::mcp::download_proxy::DownloadProxy;
use gdoc_mcp::mcp::http::{HttpServerState, run_http_server};
use gdoc_mcp::mcp::oauth_proxy::OAuthProxy;
use gdoc_mcp::mcp::stdio::run_stdio_server;
use gdoc_mcp::mcp::{ToolContext, ToolRegistry};
use gdoc_mcp::tools::{parse_enabled_tool_groups, register_all_tools};
use tracing_subscriber::EnvFilter;

fn init_logging() {
    let filter = EnvFilter::try_from_default_env()
        .or_else(|_| EnvFilter::try_new("info"))
        .unwrap();
    // Always log to stderr so stdio MCP JSON-RPC frames on stdout are never corrupted.
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .init();
}

#[cfg(target_os = "linux")]
fn current_ppid() -> Option<u32> {
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    let rparen = stat.rfind(')')?;
    let rest = stat.get(rparen + 2..)?;
    let mut fields = rest.split_whitespace();
    let _state = fields.next()?;
    fields.next()?.parse::<u32>().ok()
}

#[cfg(target_os = "linux")]
fn spawn_orphan_watchdog() {
    if let Some(initial_ppid) = current_ppid() {
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(10));
            interval.tick().await;
            loop {
                interval.tick().await;
                if let Some(ppid) = current_ppid()
                    && ppid != initial_ppid
                    && ppid == 1
                {
                    tracing::info!(
                        "Parent process (was PID {initial_ppid}) exited; reparented to init. Shutting down."
                    );
                    std::process::exit(0);
                }
            }
        });
    }
}

#[cfg(not(target_os = "linux"))]
fn spawn_orphan_watchdog() {}

fn spawn_signal_handlers() {
    tokio::spawn(async move {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            let mut sigterm = signal(SignalKind::terminate()).ok();
            let mut sighup = signal(SignalKind::hangup()).ok();
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {
                    tracing::info!("Received SIGINT — shutting down.");
                    std::process::exit(0);
                }
                _ = async {
                    if let Some(ref mut s) = sigterm { s.recv().await; } else { std::future::pending::<()>().await; }
                } => {
                    tracing::info!("Received SIGTERM — shutting down.");
                    std::process::exit(0);
                }
                _ = async {
                    if let Some(ref mut s) = sighup { s.recv().await; } else { std::future::pending::<()>().await; }
                } => {
                    tracing::info!("Received SIGHUP — shutting down.");
                    std::process::exit(0);
                }
            }
        }
        #[cfg(not(unix))]
        {
            if tokio::signal::ctrl_c().await.is_ok() {
                tracing::info!("Received Ctrl-C — shutting down.");
                std::process::exit(0);
            }
        }
    });
}

#[tokio::main]
async fn main() {
    init_logging();

    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("auth") {
        match run_auth_flow().await {
            Ok(_) => {
                tracing::info!("Authorization complete. You can now start the MCP server.");
                std::process::exit(0);
            }
            Err(err) => {
                tracing::error!("Authorization failed: {err}");
                eprintln!("Authorization failed: {err}");
                std::process::exit(1);
            }
        }
    }

    if args.get(1).map(String::as_str) == Some("--version")
        || args.get(1).map(String::as_str) == Some("-V")
    {
        println!("gdoc-mcp {}", env!("CARGO_PKG_VERSION"));
        return;
    }

    spawn_signal_handlers();

    let remote = is_remote_mode();
    let enabled_groups = match parse_enabled_tool_groups(None) {
        Ok(g) => g,
        Err(err) => {
            tracing::error!("FATAL: Invalid MCP_TOOL_GROUPS: {err}");
            std::process::exit(1);
        }
    };

    let mut registry = ToolRegistry::new();
    register_all_tools(&mut registry, &enabled_groups);
    registry.build_cache();
    tracing::info!(
        "Registered {} tools across groups: {}.",
        registry.len(),
        enabled_groups.join(", ")
    );
    let registry = Arc::new(registry);

    let http = http_client();

    let download_proxy = Arc::new(DownloadProxy::new());

    if remote {
        let missing: Vec<&str> = ["BASE_URL", "GOOGLE_CLIENT_ID", "GOOGLE_CLIENT_SECRET"]
            .into_iter()
            .filter(|k| std::env::var(k).ok().filter(|s| !s.is_empty()).is_none())
            .collect();
        if !missing.is_empty() {
            tracing::error!(
                "FATAL: Missing required env vars for httpStream mode: {}",
                missing.join(", ")
            );
            std::process::exit(1);
        }

        let base_url = std::env::var("BASE_URL").unwrap();
        let client_id = std::env::var("GOOGLE_CLIENT_ID").unwrap();
        let client_secret = std::env::var("GOOGLE_CLIENT_SECRET").unwrap();
        let encryption_key = std::env::var("TOKEN_ENCRYPTION_KEY")
            .ok()
            .filter(|s| !s.is_empty());
        let token_store = match token_store(encryption_key.is_some()) {
            Ok(path) => path,
            Err(err) => {
                tracing::error!("FATAL: {err}");
                std::process::exit(1);
            }
        };
        let port: u16 = std::env::var("PORT")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(8080);

        let mut oauth_proxy = OAuthProxy::new(
            http.clone(),
            base_url,
            ClientSecrets {
                client_id,
                client_secret,
            },
            encryption_key,
        );
        let mut persistent = false;
        if let Some(store) = token_store {
            let path = store.path.display();
            match oauth_proxy.use_token_store(store.path.clone()) {
                Ok(()) => {
                    persistent = true;
                    tracing::info!("Tokens are kept, encrypted, in {path}");
                }
                Err(err) if store.required => {
                    tracing::error!("FATAL: Cannot use token store {path}: {err}");
                    std::process::exit(1);
                }
                Err(err) => tracing::warn!("Cannot use token store {path}: {err}"),
            }
        }
        if !persistent {
            tracing::warn!(
                "Tokens are kept in memory only: users must sign in again after every restart. \
                 Set TOKEN_ENCRYPTION_KEY, and TOKEN_STORE_PATH to a writable file, to avoid it."
            );
        }
        let oauth_proxy = Arc::new(oauth_proxy);

        let domains = allowed_domains();
        if !domains.is_empty() {
            tracing::info!(
                "Remote mode: domain restriction active for [{}]",
                domains.join(", ")
            );
        }

        let state = Arc::new(HttpServerState {
            registry,
            http,
            oauth_proxy,
            download_proxy,
            allowed_domains: domains,
            stateless: parse_stateless_flag(None),
            sessions: Mutex::new(HashSet::new()),
        });

        tracing::info!("Starting in remote mode (httpStream + MCP OAuth 2.1)...");
        if let Err(err) = run_http_server(state, port).await {
            tracing::error!("FATAL: HTTP server failed: {err}");
            std::process::exit(1);
        }
    } else {
        spawn_orphan_watchdog();
        tracing::info!("Starting Ultimate Google Docs & Sheets MCP server (pure Rust)...");

        let local_auth = Arc::new(AuthProvider::Local(LocalTokenProvider::new(http.clone())));
        let google = GoogleClients::new(http, local_auth.clone());

        // Warm up auth asynchronously AFTER stdio transport is live so initialize & tools/list
        // never block or exit when credentials are missing.
        tokio::spawn(async move {
            if let Err(err) = local_auth.access_token().await {
                tracing::warn!(
                    "Google authorization is not available yet: {err}. \
                     The server is running and will answer initialize and tools/list; \
                     individual tool calls will fail until authorization succeeds. \
                     Run `gdoc-mcp auth` to complete the OAuth flow."
                );
            } else {
                tracing::info!("Google API client authorized successfully.");
            }
        });

        let ctx = ToolContext {
            google,
            is_remote: false,
            base_url: None,
            download_proxy,
        };

        if let Err(err) = run_stdio_server(registry, ctx).await {
            tracing::error!("FATAL: Stdio server failed: {err}");
            std::process::exit(1);
        }
    }
}
