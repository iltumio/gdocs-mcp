pub mod download_proxy;
pub mod http;
pub mod landing_page;
pub mod oauth_proxy;
pub mod stdio;

use std::collections::HashMap;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::Arc;

use futures_util::FutureExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::{ToolError, ToolResult};
use crate::google::GoogleClients;
use crate::mcp::download_proxy::DownloadProxy;

pub const SERVER_NAME: &str = "Ultimate Google Docs & Sheets MCP Server";
pub const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const PROTOCOL_VERSION: &str = "2024-11-05";

#[derive(Clone)]
pub struct ToolContext {
    pub google: GoogleClients,
    pub is_remote: bool,
    pub base_url: Option<String>,
    pub download_proxy: Arc<DownloadProxy>,
}

impl ToolContext {
    pub fn google(&self) -> &GoogleClients {
        &self.google
    }
}

pub type BoxToolFuture = Pin<Box<dyn Future<Output = ToolResult<String>> + Send>>;
pub type ToolHandler = Arc<dyn Fn(Value, ToolContext) -> BoxToolFuture + Send + Sync>;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ToolAnnotations {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_only_hint: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub destructive_hint: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idempotent_hint: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_world_hint: Option<bool>,
}

pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    pub annotations: Option<ToolAnnotations>,
    pub handler: ToolHandler,
}

/// Rejects arguments the schema does not declare. A misspelled option would
/// otherwise be ignored, and the tool would do something else than asked.
fn reject_unknown_keys(schema: &Value, value: &Value, path: &str) -> ToolResult<()> {
    match value {
        Value::Object(fields) => {
            let Some(known) = schema.get("properties").and_then(Value::as_object) else {
                return Ok(());
            };
            if schema.get("additionalProperties") == Some(&Value::Bool(false)) {
                let unknown: Vec<String> = fields
                    .keys()
                    .filter(|key| !known.contains_key(*key))
                    .map(|key| format!("'{key}'"))
                    .collect();
                if !unknown.is_empty() {
                    let at = if path.is_empty() {
                        String::new()
                    } else {
                        format!(" at {path}")
                    };
                    let known: Vec<&str> = known.keys().map(String::as_str).collect();
                    return Err(ToolError::user(format!(
                        "Unrecognized key(s) in object: {}{at}. Allowed: {}.",
                        unknown.join(", "),
                        known.join(", ")
                    )));
                }
            }
            for (key, field) in fields {
                if let Some(field_schema) = known.get(key) {
                    let path = if path.is_empty() {
                        key.clone()
                    } else {
                        format!("{path}.{key}")
                    };
                    reject_unknown_keys(field_schema, field, &path)?;
                }
            }
            Ok(())
        }
        Value::Array(items) => match schema.get("items") {
            Some(item_schema) => items
                .iter()
                .enumerate()
                .try_for_each(|(i, item)| {
                    reject_unknown_keys(item_schema, item, &format!("{path}[{i}]"))
                }),
            None => Ok(()),
        },
        _ => Ok(()),
    }
}

#[derive(Default)]
pub struct ToolRegistry {
    order: Vec<String>,
    tools: HashMap<String, Arc<ToolDef>>,
    cached_list_payload: Option<Value>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add<F, Fut>(
        &mut self,
        name: impl Into<String>,
        description: impl Into<String>,
        input_schema: Value,
        handler: F,
    ) where
        F: Fn(Value, ToolContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ToolResult<String>> + Send + 'static,
    {
        self.add_with_annotations(name, description, input_schema, None, handler);
    }

    pub fn add_with_annotations<F, Fut>(
        &mut self,
        name: impl Into<String>,
        description: impl Into<String>,
        input_schema: Value,
        annotations: Option<ToolAnnotations>,
        handler: F,
    ) where
        F: Fn(Value, ToolContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ToolResult<String>> + Send + 'static,
    {
        let name = name.into();
        let mut input_schema = input_schema;
        if let Some(object) = input_schema.as_object_mut()
            && object.contains_key("properties")
        {
            object
                .entry("additionalProperties")
                .or_insert(Value::Bool(false));
        }
        let schema = Arc::new(input_schema.clone());
        let handler = Arc::new(handler);
        let def = Arc::new(ToolDef {
            name: name.clone(),
            description: description.into(),
            input_schema,
            annotations,
            handler: Arc::new(move |args, ctx| {
                let schema = schema.clone();
                let handler = handler.clone();
                Box::pin(async move {
                    reject_unknown_keys(&schema, &args, "")?;
                    handler(args, ctx).await
                })
            }),
        });
        if !self.tools.contains_key(&name) {
            self.order.push(name.clone());
        }
        self.tools.insert(name, def);
        self.cached_list_payload = None;
    }

    pub fn len(&self) -> usize {
        self.order.len()
    }

    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    pub fn tool_names(&self) -> Vec<&str> {
        self.order.iter().map(|s| s.as_str()).collect()
    }

    pub fn get(&self, name: &str) -> Option<Arc<ToolDef>> {
        self.tools.get(name).cloned()
    }

    /// Precomputes the `tools/list` payload once so repeated calls avoid rebuilding schemas.
    pub fn build_cache(&mut self) {
        self.cached_list_payload = Some(self.compute_tools_list_payload());
    }

    pub fn tools_list_payload(&self) -> Value {
        if let Some(ref cached) = self.cached_list_payload {
            return cached.clone();
        }
        self.compute_tools_list_payload()
    }

    fn compute_tools_list_payload(&self) -> Value {
        let items: Vec<Value> = self
            .order
            .iter()
            .filter_map(|name| self.tools.get(name))
            .map(|t| {
                let mut obj = json!({
                    "name": t.name,
                    "description": t.description,
                    "inputSchema": t.input_schema,
                });
                if let Some(ref ann) = t.annotations {
                    obj["annotations"] = serde_json::to_value(ann).unwrap_or(Value::Null);
                }
                obj
            })
            .collect();
        json!({ "tools": items })
    }
}

#[derive(Debug, Deserialize)]
pub struct JsonRpcRequest {
    #[allow(dead_code)]
    pub jsonrpc: Option<String>,
    pub id: Option<Value>,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Debug, Serialize)]
pub struct JsonRpcResponse {
    pub jsonrpc: &'static str,
    pub id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

#[derive(Debug, Serialize)]
pub struct JsonRpcError {
    pub code: i32,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl JsonRpcResponse {
    pub fn ok(id: Value, result: Value) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: Value, code: i32, message: impl Into<String>) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            result: None,
            error: Some(JsonRpcError {
                code,
                message: message.into(),
                data: None,
            }),
        }
    }
}

/// Dispatches a single MCP JSON-RPC request. Returns `None` for notifications (no `id`).
pub async fn handle_rpc_request(
    registry: &ToolRegistry,
    ctx: Option<ToolContext>,
    req: JsonRpcRequest,
) -> Option<JsonRpcResponse> {
    let id = match req.id {
        Some(id) => id,
        None => {
            // Notification (e.g., notifications/initialized, notifications/cancelled)
            return None;
        }
    };

    match req.method.as_str() {
        "initialize" => {
            let client_version = req
                .params
                .get("protocolVersion")
                .and_then(|v| v.as_str())
                .unwrap_or(PROTOCOL_VERSION);
            let negotiated = match client_version {
                "2025-06-18" | "2025-03-26" | "2024-11-05" => client_version,
                _ => PROTOCOL_VERSION,
            };
            Some(JsonRpcResponse::ok(
                id,
                json!({
                    "protocolVersion": negotiated,
                    "capabilities": {
                        "tools": {
                            "listChanged": false
                        }
                    },
                    "serverInfo": {
                        "name": SERVER_NAME,
                        "version": SERVER_VERSION
                    }
                }),
            ))
        }
        "ping" => Some(JsonRpcResponse::ok(id, json!({}))),
        "tools/list" => Some(JsonRpcResponse::ok(id, registry.tools_list_payload())),
        "tools/call" => {
            let Some(tool_name) = req.params.get("name").and_then(|v| v.as_str()) else {
                return Some(JsonRpcResponse::err(
                    id,
                    -32602,
                    "Invalid params: missing tool 'name'",
                ));
            };
            let arguments = req
                .params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));

            let Some(tool) = registry.get(tool_name) else {
                return Some(JsonRpcResponse::err(
                    id,
                    -32602,
                    format!("Unknown tool: {tool_name}"),
                ));
            };

            let Some(tool_ctx) = ctx else {
                return Some(JsonRpcResponse::ok(
                    id,
                    json!({
                        "content": [{ "type": "text", "text": "Authentication required." }],
                        "isError": true
                    }),
                ));
            };

            // A bug in one tool must still produce a reply: on stdio the client
            // would otherwise wait for it forever.
            let call = AssertUnwindSafe(async { (tool.handler)(arguments, tool_ctx).await });
            let outcome = call.catch_unwind().await.unwrap_or_else(|_| {
                Err(ToolError::internal(format!(
                    "Internal error: {tool_name} crashed. If it makes changes, some may have been applied: check before retrying."
                )))
            });

            match outcome {
                Ok(text) => Some(JsonRpcResponse::ok(
                    id,
                    json!({
                        "content": [{ "type": "text", "text": text }]
                    }),
                )),
                Err(ToolError::User(msg)) => Some(JsonRpcResponse::ok(
                    id,
                    json!({
                        "content": [{ "type": "text", "text": msg }],
                        "isError": true
                    }),
                )),
                Err(ToolError::Internal(msg)) => {
                    tracing::error!("Internal error in tool {tool_name}: {msg}");
                    Some(JsonRpcResponse::ok(
                        id,
                        json!({
                            "content": [{ "type": "text", "text": msg }],
                            "isError": true
                        }),
                    ))
                }
            }
        }
        "resources/list" => Some(JsonRpcResponse::ok(id, json!({ "resources": [] }))),
        "prompts/list" => Some(JsonRpcResponse::ok(id, json!({ "prompts": [] }))),
        other => Some(JsonRpcResponse::err(
            id,
            -32601,
            format!("Method not found: {other}"),
        )),
    }
}
