use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::{ToolError, ToolResult};
use crate::google::GoogleApiError;

/// File types supported by an Apps Script project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub enum AppsScriptFileType {
    #[serde(rename = "SERVER_JS")]
    ServerJs,
    #[serde(rename = "HTML")]
    Html,
    #[serde(rename = "JSON")]
    Json,
}

impl AppsScriptFileType {
    pub fn as_str(self) -> &'static str {
        match self {
            AppsScriptFileType::ServerJs => "SERVER_JS",
            AppsScriptFileType::Html => "HTML",
            AppsScriptFileType::Json => "JSON",
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AppsScriptFileInput {
    pub name: String,
    #[serde(default)]
    pub r#type: Option<AppsScriptFileType>,
    pub source: String,
}

impl AppsScriptFileInput {
    pub fn validate(&self) -> ToolResult<()> {
        if self.name.is_empty() {
            return Err(ToolError::user("File name must not be empty."));
        }
        Ok(())
    }
}

pub const MANIFEST_FILE_NAME: &str = "appsscript";

/// Minimal manifest used when a project has none and the caller did not supply one.
pub const DEFAULT_MANIFEST_SOURCE: &str = "{\n  \"timeZone\": \"Etc/GMT\",\n  \"dependencies\": {},\n  \"exceptionLogging\": \"STACKDRIVER\",\n  \"runtimeVersion\": \"V8\"\n}";

pub fn apps_script_file_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["name", "source"],
        "properties": {
            "name": {
                "type": "string",
                "minLength": 1,
                "description": "File name without extension, e.g. \"Code\" or \"appsscript\". The manifest file must be named \"appsscript\"."
            },
            "type": {
                "type": "string",
                "enum": ["SERVER_JS", "HTML", "JSON"],
                "description": "File type. Inferred from the name when omitted: \"appsscript\" becomes JSON, names ending in .html become HTML, everything else becomes SERVER_JS."
            },
            "source": {
                "type": "string",
                "description": "Full file content."
            }
        }
    })
}

/// Strips a trailing extension so callers may pass either "Code" or "Code.gs".
fn strip_extension(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    for ext in [".gs", ".js", ".html", ".json"] {
        if lower.ends_with(ext) {
            return name[..name.len() - ext.len()].to_string();
        }
    }
    name.to_string()
}

/// Derives the Apps Script file type from a file name when the caller omitted it.
pub fn infer_file_type(name: &str) -> AppsScriptFileType {
    let lower = name.to_ascii_lowercase();
    if strip_extension(&lower) == MANIFEST_FILE_NAME {
        return AppsScriptFileType::Json;
    }
    if lower.ends_with(".html") {
        return AppsScriptFileType::Html;
    }
    AppsScriptFileType::ServerJs
}

/// Normalises caller input into the shape the Apps Script API expects.
pub fn to_api_files(files: &[AppsScriptFileInput]) -> Vec<Value> {
    files
        .iter()
        .map(|file| {
            let file_type = file.r#type.unwrap_or_else(|| infer_file_type(&file.name));
            json!({
                "name": strip_extension(&file.name),
                "type": file_type.as_str(),
                "source": file.source,
            })
        })
        .collect()
}

/// Merges incoming files over the files already in the project.
/// Files with the same name are replaced; every other existing file is kept.
pub fn merge_files(existing: &[Value], incoming: &[Value]) -> Vec<Value> {
    let mut result: Vec<Value> = Vec::new();
    let mut index_by_name: HashMap<String, usize> = HashMap::new();

    for file in existing.iter().chain(incoming.iter()) {
        let Some(name) = file
            .get("name")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if let Some(&idx) = index_by_name.get(name) {
            result[idx] = file.clone();
        } else {
            index_by_name.insert(name.to_string(), result.len());
            result.push(file.clone());
        }
    }

    result
}

/// The API rejects an update whose payload has no manifest, so fall back to the
/// project's current manifest and finally to a minimal default.
pub fn ensure_manifest(files: Vec<Value>, existing: &[Value]) -> Vec<Value> {
    if files
        .iter()
        .any(|file| file.get("name").and_then(|v| v.as_str()) == Some(MANIFEST_FILE_NAME))
    {
        return files;
    }

    let manifest = existing
        .iter()
        .find(|file| file.get("name").and_then(|v| v.as_str()) == Some(MANIFEST_FILE_NAME))
        .cloned()
        .unwrap_or_else(|| {
            json!({
                "name": MANIFEST_FILE_NAME,
                "type": "JSON",
                "source": DEFAULT_MANIFEST_SOURCE,
            })
        });

    let mut out = Vec::with_capacity(files.len() + 1);
    out.push(manifest);
    out.extend(files);
    out
}

/// Turns raw Google API failures into messages that say what to do next.
pub fn to_user_error(err: &GoogleApiError, action: &str) -> ToolError {
    let message = err.message.as_str();
    let message_lower = message.to_ascii_lowercase();
    let status = err.status;

    if status == Some(403) && message_lower.contains("apps script api") {
        return ToolError::user(
            "The Apps Script API is turned off for this Google account. Enable it at https://script.google.com/home/usersettings and try again.",
        );
    }
    if status == Some(403) {
        return ToolError::user(format!(
            "Permission denied while {action}. The account needs edit access to the project, and the OAuth token needs the script.projects scope - re-authorize if the token predates that scope."
        ));
    }
    if status == Some(404) {
        return ToolError::user(format!(
            "Not found while {action}. Check the script ID - it is the long ID in the /projects/<scriptId>/ part of the Apps Script editor URL, not the spreadsheet ID."
        ));
    }
    if status == Some(400) && message_lower.contains("parent") {
        return ToolError::user(
            "Invalid parentId. It must be the file ID of an existing Doc, Sheet, Slides or Form that the account can edit.",
        );
    }
    let detail = if message.is_empty() {
        "Unknown error"
    } else {
        message
    };
    ToolError::user(format!("Failed while {action}: {detail}"))
}

/// Editor URL for a script project.
pub fn script_url(script_id: &str) -> String {
    format!("https://script.google.com/d/{script_id}/edit")
}
