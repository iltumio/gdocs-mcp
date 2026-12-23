use std::sync::Arc;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::task::JoinSet;

use crate::mcp::{JsonRpcRequest, JsonRpcResponse, ToolContext, ToolRegistry, handle_rpc_request};

pub async fn run_stdio_server(
    registry: Arc<ToolRegistry>,
    ctx: ToolContext,
) -> std::io::Result<()> {
    let stdin = tokio::io::stdin();
    let stdout = Arc::new(tokio::sync::Mutex::new(tokio::io::stdout()));
    let mut reader = BufReader::new(stdin).lines();
    let mut in_flight: JoinSet<()> = JoinSet::new();

    tracing::info!("MCP Server running using stdio. Awaiting client connection...");

    while let Some(line) = reader.next_line().await? {
        // Reap any already-finished tasks so JoinSet never grows unboundedly.
        while in_flight.try_join_next().is_some() {}

        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        // Support both single JSON-RPC object and JSON-RPC batch arrays.
        if trimmed.starts_with('[') {
            match serde_json::from_str::<Vec<JsonRpcRequest>>(trimmed) {
                Ok(batch) => {
                    let registry = registry.clone();
                    let ctx = ctx.clone();
                    let stdout = stdout.clone();
                    in_flight.spawn(async move {
                        let mut responses = Vec::new();
                        for req in batch {
                            if let Some(resp) =
                                handle_rpc_request(&registry, Some(ctx.clone()), req).await
                            {
                                responses.push(resp);
                            }
                        }
                        if !responses.is_empty()
                            && let Ok(out) = serde_json::to_string(&responses)
                        {
                            let mut guard = stdout.lock().await;
                            let _ = guard.write_all(out.as_bytes()).await;
                            let _ = guard.write_all(b"\n").await;
                            let _ = guard.flush().await;
                        }
                    });
                }
                Err(e) => {
                    let resp = JsonRpcResponse::err(
                        serde_json::Value::Null,
                        -32700,
                        format!("Parse error: {e}"),
                    );
                    let out = serde_json::to_string(&resp).unwrap_or_default();
                    let mut guard = stdout.lock().await;
                    guard.write_all(out.as_bytes()).await?;
                    guard.write_all(b"\n").await?;
                    guard.flush().await?;
                }
            }
            continue;
        }

        let parsed = serde_json::from_str::<JsonRpcRequest>(trimmed);
        let registry = registry.clone();
        let ctx = ctx.clone();
        let stdout = stdout.clone();

        match parsed {
            Ok(req) => {
                // Spawn concurrent request handling so slow Google API calls don't block ping/tools/list.
                in_flight.spawn(async move {
                    if let Some(resp) = handle_rpc_request(&registry, Some(ctx), req).await
                        && let Ok(out) = serde_json::to_string(&resp)
                    {
                        let mut guard = stdout.lock().await;
                        let _ = guard.write_all(out.as_bytes()).await;
                        let _ = guard.write_all(b"\n").await;
                        let _ = guard.flush().await;
                    }
                });
            }
            Err(e) => {
                let resp = JsonRpcResponse::err(
                    serde_json::Value::Null,
                    -32700,
                    format!("Parse error: {e}"),
                );
                let out = serde_json::to_string(&resp).unwrap_or_default();
                let mut guard = stdout.lock().await;
                guard.write_all(out.as_bytes()).await?;
                guard.write_all(b"\n").await?;
                guard.flush().await?;
            }
        }
    }

    // Drain any in-flight responses before shutting down on stdin EOF.
    while in_flight.join_next().await.is_some() {}

    tracing::info!("stdin closed — MCP host disconnected. Shutting down.");
    Ok(())
}
