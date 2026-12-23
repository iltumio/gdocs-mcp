use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::error::{ToolError, ToolResult};
use crate::mcp::{ToolContext, ToolRegistry};
use crate::tools::script::apps_script_shared::{
    AppsScriptFileInput, apps_script_file_schema, ensure_manifest, merge_files, script_url,
    to_api_files, to_user_error,
};

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
enum UpdateMode {
    #[default]
    Merge,
    Replace,
}

impl UpdateMode {
    fn as_str(self) -> &'static str {
        match self {
            UpdateMode::Merge => "merge",
            UpdateMode::Replace => "replace",
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UpdateAppsScriptContentArgs {
    script_id: String,
    files: Vec<AppsScriptFileInput>,
    #[serde(default)]
    mode: UpdateMode,
}

pub fn register(registry: &mut ToolRegistry) {
    let schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["scriptId", "files"],
        "properties": {
            "scriptId": {
                "type": "string",
                "minLength": 1,
                "description": "Script project ID - the long ID in the /projects/<scriptId>/ part of the Apps Script editor URL."
            },
            "files": {
                "type": "array",
                "minItems": 1,
                "items": apps_script_file_schema(),
                "description": "Files to write. Each one replaces the file of the same name."
            },
            "mode": {
                "type": "string",
                "enum": ["merge", "replace"],
                "default": "merge",
                "description": "merge: keep files that are not in this call (default, safe). replace: delete every file not listed here."
            }
        }
    });

    registry.add(
        "updateAppsScriptContent",
        "Writes files into an existing Apps Script project. Default mode \"merge\" replaces same-named files and keeps the rest; mode \"replace\" makes the project contain exactly the files passed in. The manifest is preserved automatically.",
        schema,
        execute,
    );
}

async fn execute(raw_args: Value, ctx: ToolContext) -> ToolResult<String> {
    let args: UpdateAppsScriptContentArgs = serde_json::from_value(raw_args)
        .map_err(|e| ToolError::user(format!("Invalid parameters: {e}")))?;

    if args.script_id.is_empty() {
        return Err(ToolError::user("scriptId must not be empty."));
    }
    if args.files.is_empty() {
        return Err(ToolError::user("files must contain at least one file."));
    }
    for file in &args.files {
        file.validate()?;
    }

    tracing::info!(
        "Updating Apps Script project {} ({}, {} file(s))",
        args.script_id,
        args.mode.as_str(),
        args.files.len()
    );

    let current = ctx
        .google
        .script()
        .projects_get_content(&args.script_id)
        .await
        .map_err(|err| {
            tracing::error!("Error updating Apps Script project: {}", err);
            to_user_error(&err, "updating the Apps Script project")
        })?;

    let existing = current
        .get("files")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let incoming = to_api_files(&args.files);

    let combined = match args.mode {
        UpdateMode::Merge => merge_files(&existing, &incoming),
        UpdateMode::Replace => incoming.clone(),
    };
    let payload = ensure_manifest(combined, &existing);

    let response = ctx
        .google
        .script()
        .projects_update_content(&args.script_id, &json!({ "files": payload }))
        .await
        .map_err(|err| {
            tracing::error!("Error updating Apps Script project: {}", err);
            to_user_error(&err, "updating the Apps Script project")
        })?;

    let written_count = response
        .get("files")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(payload.len());

    let removed: Vec<String> = match args.mode {
        UpdateMode::Replace => existing
            .iter()
            .filter_map(|file| file.get("name").and_then(|v| v.as_str()))
            .filter(|name| {
                !name.is_empty()
                    && !payload
                        .iter()
                        .any(|file| file.get("name").and_then(|v| v.as_str()) == Some(*name))
            })
            .map(ToString::to_string)
            .collect(),
        UpdateMode::Merge => Vec::new(),
    };

    let updated: Vec<String> = incoming
        .iter()
        .filter_map(|file| {
            file.get("name")
                .and_then(|v| v.as_str())
                .map(ToString::to_string)
        })
        .collect();

    let mut out = Map::new();
    out.insert("scriptId".to_string(), json!(args.script_id));
    out.insert("url".to_string(), json!(script_url(&args.script_id)));
    out.insert("mode".to_string(), json!(args.mode.as_str()));
    out.insert("filesInProject".to_string(), json!(written_count));
    out.insert("updated".to_string(), json!(updated));
    if !removed.is_empty() {
        out.insert("removed".to_string(), json!(removed));
    }

    serde_json::to_string_pretty(&Value::Object(out))
        .map_err(|e| ToolError::internal(format!("Failed to serialize response: {e}")))
}
