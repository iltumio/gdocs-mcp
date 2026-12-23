use reqwest::Method;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::error::{ToolError, ToolResult};
use crate::google::url_encode_segment;
use crate::mcp::{ToolContext, ToolRegistry};
use crate::tools::script::apps_script_shared::{script_url, to_user_error};

fn default_include_source() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GetAppsScriptContentArgs {
    script_id: String,
    #[serde(default)]
    version_number: Option<i64>,
    #[serde(default = "default_include_source")]
    include_source: bool,
}

pub fn register(registry: &mut ToolRegistry) {
    let schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["scriptId"],
        "properties": {
            "scriptId": {
                "type": "string",
                "minLength": 1,
                "description": "Script project ID - the long ID in the /projects/<scriptId>/ part of the Apps Script editor URL. This is not the spreadsheet ID."
            },
            "versionNumber": {
                "type": "integer",
                "minimum": 1,
                "description": "Read a specific saved version instead of the current draft."
            },
            "includeSource": {
                "type": "boolean",
                "default": true,
                "description": "Set to false to list file names and types without their content."
            }
        }
    });

    registry.add(
        "getAppsScriptContent",
        "Reads the files of an Apps Script project. Use it before updateAppsScriptContent to see what is already there, or to review code that is currently deployed.",
        schema,
        execute,
    );
}

async fn execute(raw_args: Value, ctx: ToolContext) -> ToolResult<String> {
    let args: GetAppsScriptContentArgs = serde_json::from_value(raw_args)
        .map_err(|e| ToolError::user(format!("Invalid parameters: {e}")))?;

    if args.script_id.is_empty() {
        return Err(ToolError::user("scriptId must not be empty."));
    }
    if let Some(version) = args.version_number {
        if version <= 0 {
            return Err(ToolError::user("versionNumber must be a positive integer."));
        }
    }

    tracing::info!("Reading Apps Script project {}", args.script_id);

    let response = if let Some(version) = args.version_number {
        let url = format!(
            "{}/v1/projects/{}/content",
            ctx.google.endpoints.script,
            url_encode_segment(&args.script_id)
        );
        ctx.google
            .request_json(
                Method::GET,
                &url,
                &[("versionNumber", version.to_string())],
                None,
            )
            .await
    } else {
        ctx.google
            .script()
            .projects_get_content(&args.script_id)
            .await
    }
    .map_err(|err| {
        tracing::error!("Error reading Apps Script project: {}", err);
        to_user_error(&err, "reading the Apps Script project")
    })?;

    let files: Vec<Value> = response
        .get("files")
        .and_then(|v| v.as_array())
        .map(|items| {
            items
                .iter()
                .map(|file| {
                    let mut obj = Map::new();
                    if let Some(name) = file.get("name") {
                        obj.insert("name".to_string(), name.clone());
                    }
                    if let Some(file_type) = file.get("type") {
                        obj.insert("type".to_string(), file_type.clone());
                    }
                    if args.include_source {
                        if let Some(source) = file.get("source") {
                            obj.insert("source".to_string(), source.clone());
                        }
                    } else {
                        let lines = count_lines(file.get("source").and_then(|v| v.as_str()));
                        obj.insert("lines".to_string(), json!(lines));
                    }
                    Value::Object(obj)
                })
                .collect()
        })
        .unwrap_or_default();

    let mut out = Map::new();
    out.insert("scriptId".to_string(), json!(args.script_id));
    out.insert("url".to_string(), json!(script_url(&args.script_id)));
    if let Some(version) = args.version_number {
        out.insert("versionNumber".to_string(), json!(version));
    }
    out.insert("fileCount".to_string(), json!(files.len()));
    out.insert("files".to_string(), Value::Array(files));

    serde_json::to_string_pretty(&Value::Object(out))
        .map_err(|e| ToolError::internal(format!("Failed to serialize response: {e}")))
}

fn count_lines(source: Option<&str>) -> usize {
    match source {
        None | Some("") => 0,
        Some(s) => s.split('\n').count(),
    }
}
