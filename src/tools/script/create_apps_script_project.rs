use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::error::{ToolError, ToolResult};
use crate::mcp::{ToolContext, ToolRegistry};
use crate::tools::script::apps_script_shared::{
    AppsScriptFileInput, apps_script_file_schema, ensure_manifest, script_url, to_api_files,
    to_user_error,
};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateAppsScriptProjectArgs {
    title: String,
    #[serde(default)]
    parent_id: Option<String>,
    #[serde(default)]
    files: Option<Vec<AppsScriptFileInput>>,
}

pub fn register(registry: &mut ToolRegistry) {
    let schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["title"],
        "properties": {
            "title": {
                "type": "string",
                "minLength": 1,
                "description": "Title of the new script project."
            },
            "parentId": {
                "type": "string",
                "description": "File ID of the Doc, Sheet, Slides or Form to bind the project to (a container-bound script). Omit to create a standalone project in Drive."
            },
            "files": {
                "type": "array",
                "items": apps_script_file_schema(),
                "description": "Initial files to write after the project is created. A manifest is added automatically when the list has none."
            }
        }
    });

    registry.add(
        "createAppsScriptProject",
        "Creates an Apps Script project, optionally bound to a Doc, Sheet, Slides or Form so its triggers and custom menus run inside that file. Optionally writes the initial files in the same call. Requires the Apps Script API to be enabled at https://script.google.com/home/usersettings.",
        schema,
        execute,
    );
}

async fn execute(raw_args: Value, ctx: ToolContext) -> ToolResult<String> {
    let args: CreateAppsScriptProjectArgs = serde_json::from_value(raw_args)
        .map_err(|e| ToolError::user(format!("Invalid parameters: {e}")))?;

    if args.title.is_empty() {
        return Err(ToolError::user("title must not be empty."));
    }
    if let Some(ref files) = args.files {
        for file in files {
            file.validate()?;
        }
    }

    let parent_id = args.parent_id.filter(|s| !s.is_empty());

    tracing::info!(
        "Creating Apps Script project \"{}\"{}",
        args.title,
        match &parent_id {
            Some(pid) => format!(" bound to {pid}"),
            None => " (standalone)".to_string(),
        }
    );

    let mut request_body = Map::new();
    request_body.insert("title".to_string(), json!(args.title));
    if let Some(ref pid) = parent_id {
        request_body.insert("parentId".to_string(), json!(pid));
    }

    let created = ctx
        .google
        .script()
        .projects_create(&Value::Object(request_body))
        .await
        .map_err(|err| {
            tracing::error!("Error creating Apps Script project: {}", err);
            to_user_error(&err, "creating the Apps Script project")
        })?;

    let script_id = created
        .get("scriptId")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ToolError::user("Project was created but the API returned no scriptId.")
        })?
        .to_string();

    let mut files_written: Option<usize> = None;
    if let Some(ref files) = args.files {
        if !files.is_empty() {
            let script = ctx.google.script();
            // A freshly created project already carries a default manifest; keep it
            // unless the caller supplied one of their own.
            let write_result: Result<usize, String> =
                match script.projects_get_content(&script_id).await {
                    Ok(current) => {
                        let existing = current
                            .get("files")
                            .and_then(|v| v.as_array())
                            .cloned()
                            .unwrap_or_default();
                        let payload = ensure_manifest(to_api_files(files), &existing);
                        let count = payload.len();
                        script
                            .projects_update_content(&script_id, &json!({ "files": payload }))
                            .await
                            .map(|_| count)
                            .map_err(|e| e.to_string())
                    }
                    Err(e) => Err(e.to_string()),
                };

            match write_result {
                Ok(count) => {
                    files_written = Some(count);
                }
                Err(err_msg) => {
                    tracing::warn!("Project created but writing files failed: {}", err_msg);
                    let partial = json!({
                        "scriptId": script_id,
                        "url": script_url(&script_id),
                        "filesWritten": 0,
                        "warning": format!(
                            "Project created, but writing the initial files failed: {err_msg}. Retry with updateAppsScriptContent."
                        ),
                    });
                    return serde_json::to_string_pretty(&partial).map_err(|e| {
                        ToolError::internal(format!("Failed to serialize response: {e}"))
                    });
                }
            }
        }
    }

    let mut out = Map::new();
    out.insert("scriptId".to_string(), json!(script_id));
    out.insert("url".to_string(), json!(script_url(&script_id)));
    out.insert("bound".to_string(), Value::Bool(parent_id.is_some()));
    if let Some(count) = files_written {
        out.insert("filesWritten".to_string(), json!(count));
    }

    serde_json::to_string_pretty(&Value::Object(out))
        .map_err(|e| ToolError::internal(format!("Failed to serialize response: {e}")))
}
