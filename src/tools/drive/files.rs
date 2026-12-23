use serde_json::{Map, Value, json};

use crate::error::ToolError;
use crate::markdown::{InsertMarkdownOptions, format_insert_result, insert_markdown};
use crate::mcp::{ToolContext, ToolRegistry};

use super::{
    insert_if_present, opt_bool, opt_enum, opt_str, pretty_json, req_enum, req_non_empty_str,
    req_str,
};

pub fn register_create_folder(registry: &mut ToolRegistry) {
    registry.add(
        "createFolder",
        "Creates a new folder in Google Drive. Optionally places it inside an existing parent folder.",
        json!({
            "type": "object",
            "properties": {
                "name": {
                    "type": "string",
                    "minLength": 1,
                    "description": "Name for the new folder."
                },
                "parentFolderId": {
                    "type": "string",
                    "description": "Parent folder ID. If not provided, creates folder in Drive root."
                }
            },
            "required": ["name"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let name = req_non_empty_str(&args, "name")?.to_string();
            let parent_folder_id = opt_str(&args, "parentFolderId")
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);

            tracing::info!(
                "Creating folder \"{name}\" {}",
                parent_folder_id
                    .as_deref()
                    .map(|id| format!("in parent {id}"))
                    .unwrap_or_else(|| "in root".to_string())
            );

            let mut metadata = json!({
                "name": name,
                "mimeType": "application/vnd.google-apps.folder",
            });
            if let Some(ref pid) = parent_folder_id {
                metadata["parents"] = json!([pid]);
            }

            let folder = ctx
                .google()
                .drive()
                .files_create(
                    &[
                        ("fields", "id,name,parents,webViewLink".to_string()),
                        ("supportsAllDrives", "true".to_string()),
                    ],
                    &metadata,
                )
                .await
                .map_err(|e| {
                    tracing::error!("Error creating folder: {}", e.message);
                    if e.status == Some(404) {
                        ToolError::user("Parent folder not found. Check the parent folder ID.")
                    } else if e.status == Some(403) {
                        ToolError::user(
                            "Permission denied. Make sure you have write access to the parent folder.",
                        )
                    } else {
                        ToolError::user(format!("Failed to create folder: {}", e.message))
                    }
                })?;

            let mut out = Map::new();
            insert_if_present(&mut out, "id", folder.get("id"));
            insert_if_present(&mut out, "name", folder.get("name"));
            insert_if_present(&mut out, "url", folder.get("webViewLink"));
            pretty_json(&Value::Object(out))
        },
    );
}

pub fn register_move_file(registry: &mut ToolRegistry) {
    registry.add(
        "moveFile",
        "Moves a file or folder to a different Drive folder. By default adds the new parent while keeping existing parents; set removeFromAllParents=true for a true move.",
        json!({
            "type": "object",
            "properties": {
                "fileId": {
                    "type": "string",
                    "description": "The file or folder ID from a Google Drive URL or a previous tool result."
                },
                "newParentId": {
                    "type": "string",
                    "description": "ID of the destination folder. Use \"root\" for Drive root."
                },
                "removeFromAllParents": {
                    "type": "boolean",
                    "default": false,
                    "description": "If true, removes from all current parents. If false, adds to new parent while keeping existing parents."
                }
            },
            "required": ["fileId", "newParentId"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let file_id = req_str(&args, "fileId")?.to_string();
            let new_parent_id = req_str(&args, "newParentId")?.to_string();
            let remove_from_all_parents = opt_bool(&args, "removeFromAllParents", false);

            tracing::info!("Moving file {file_id} to folder {new_parent_id}");

            let drive = ctx.google().drive();
            let file_info = drive
                .files_get(
                    &file_id,
                    &[
                        ("fields", "name,parents".to_string()),
                        ("supportsAllDrives", "true".to_string()),
                    ],
                )
                .await
                .map_err(|e| {
                    tracing::error!("Error moving file: {}", e.message);
                    if e.status == Some(404) {
                        ToolError::user("File or destination folder not found. Check the IDs.")
                    } else if e.status == Some(403) {
                        ToolError::user(
                            "Permission denied. Make sure you have write access to both source and destination.",
                        )
                    } else {
                        ToolError::user(format!("Failed to move file: {}", e.message))
                    }
                })?;

            let file_name = file_info
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let current_parents: Vec<&str> = file_info
                .get("parents")
                .and_then(|v| v.as_array())
                .map(|arr| arr.iter().filter_map(|p| p.as_str()).collect())
                .unwrap_or_default();

            let mut params = vec![
                ("addParents", new_parent_id),
                ("fields", "id,name,parents".to_string()),
                ("supportsAllDrives", "true".to_string()),
            ];
            if remove_from_all_parents && !current_parents.is_empty() {
                params.push(("removeParents", current_parents.join(",")));
            }

            let response = drive
                .files_update(&file_id, &params, &json!({}))
                .await
                .map_err(|e| {
                    tracing::error!("Error moving file: {}", e.message);
                    if e.status == Some(404) {
                        ToolError::user("File or destination folder not found. Check the IDs.")
                    } else if e.status == Some(403) {
                        ToolError::user(
                            "Permission denied. Make sure you have write access to both source and destination.",
                        )
                    } else {
                        ToolError::user(format!("Failed to move file: {}", e.message))
                    }
                })?;

            let result_id = response
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or(&file_id);
            let action = if remove_from_all_parents {
                "moved"
            } else {
                "copied"
            };
            Ok(format!(
                "Successfully {action} \"{file_name}\" to new location.\nFile ID: {result_id}"
            ))
        },
    );
}

pub fn register_copy_file(registry: &mut ToolRegistry) {
    registry.add(
        "copyFile",
        "Creates a copy of a file or document in Google Drive. Returns the new copy's ID and URL.",
        json!({
            "type": "object",
            "properties": {
                "fileId": {
                    "type": "string",
                    "description": "The file or folder ID from a Google Drive URL or a previous tool result."
                },
                "newName": {
                    "type": "string",
                    "description": "Name for the copied file. If not provided, will use \"Copy of [original name]\"."
                },
                "parentFolderId": {
                    "type": "string",
                    "description": "ID of folder where copy should be placed. If not provided, places in same location as original."
                }
            },
            "required": ["fileId"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let file_id = req_str(&args, "fileId")?.to_string();
            let new_name = opt_str(&args, "newName")
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let parent_folder_id = opt_str(&args, "parentFolderId")
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);

            tracing::info!(
                "Copying file {file_id}{}",
                new_name
                    .as_deref()
                    .map(|n| format!(" as \"{n}\""))
                    .unwrap_or_default()
            );

            let drive = ctx.google().drive();
            let original_file = drive
                .files_get(
                    &file_id,
                    &[
                        ("fields", "name,parents".to_string()),
                        ("supportsAllDrives", "true".to_string()),
                    ],
                )
                .await
                .map_err(|e| {
                    tracing::error!("Error copying file: {}", e.message);
                    if e.status == Some(404) {
                        ToolError::user(
                            "Original file or destination folder not found. Check the IDs.",
                        )
                    } else if e.status == Some(403) {
                        ToolError::user(
                            "Permission denied. Make sure you have read access to the original file and write access to the destination.",
                        )
                    } else {
                        ToolError::user(format!("Failed to copy file: {}", e.message))
                    }
                })?;

            let original_name = original_file
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let target_name = new_name.unwrap_or_else(|| format!("Copy of {original_name}"));

            let mut copy_metadata = json!({ "name": target_name });
            if let Some(ref pid) = parent_folder_id {
                copy_metadata["parents"] = json!([pid]);
            } else if let Some(parents) = original_file.get("parents")
                && !parents.is_null()
            {
                copy_metadata["parents"] = parents.clone();
            }

            let copied_file = drive
                .files_copy(
                    &file_id,
                    &[
                        ("fields", "id,name,webViewLink".to_string()),
                        ("supportsAllDrives", "true".to_string()),
                    ],
                    &copy_metadata,
                )
                .await
                .map_err(|e| {
                    tracing::error!("Error copying file: {}", e.message);
                    if e.status == Some(404) {
                        ToolError::user(
                            "Original file or destination folder not found. Check the IDs.",
                        )
                    } else if e.status == Some(403) {
                        ToolError::user(
                            "Permission denied. Make sure you have read access to the original file and write access to the destination.",
                        )
                    } else {
                        ToolError::user(format!("Failed to copy file: {}", e.message))
                    }
                })?;

            let mut out = Map::new();
            insert_if_present(&mut out, "id", copied_file.get("id"));
            insert_if_present(&mut out, "name", copied_file.get("name"));
            insert_if_present(&mut out, "url", copied_file.get("webViewLink"));
            pretty_json(&Value::Object(out))
        },
    );
}

pub fn register_rename_file(registry: &mut ToolRegistry) {
    registry.add(
        "renameFile",
        "Renames a file or folder in Google Drive. Returns the updated file info.",
        json!({
            "type": "object",
            "properties": {
                "fileId": {
                    "type": "string",
                    "description": "The file or folder ID from a Google Drive URL or a previous tool result."
                },
                "newName": {
                    "type": "string",
                    "minLength": 1,
                    "description": "New name for the file or folder."
                }
            },
            "required": ["fileId", "newName"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let file_id = req_str(&args, "fileId")?.to_string();
            let new_name = req_non_empty_str(&args, "newName")?.to_string();

            tracing::info!("Renaming file {file_id} to \"{new_name}\"");

            let file = ctx
                .google()
                .drive()
                .files_update(
                    &file_id,
                    &[
                        ("fields", "id,name,webViewLink".to_string()),
                        ("supportsAllDrives", "true".to_string()),
                    ],
                    &json!({ "name": new_name }),
                )
                .await
                .map_err(|e| {
                    tracing::error!("Error renaming file: {}", e.message);
                    if e.status == Some(404) {
                        ToolError::user("File not found. Check the file ID.")
                    } else if e.status == Some(403) {
                        ToolError::user(
                            "Permission denied. Make sure you have write access to this file.",
                        )
                    } else {
                        ToolError::user(format!("Failed to rename file: {}", e.message))
                    }
                })?;

            let name = file.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let id = file.get("id").and_then(|v| v.as_str()).unwrap_or(&file_id);
            let link = file
                .get("webViewLink")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            Ok(format!(
                "Successfully renamed to \"{name}\" (ID: {id})\nLink: {link}"
            ))
        },
    );
}

pub fn register_delete_file(registry: &mut ToolRegistry) {
    registry.add(
        "deleteFile",
        "Moves a file or folder to the trash, or permanently deletes it. Set permanent=true for irreversible deletion.",
        json!({
            "type": "object",
            "properties": {
                "fileId": {
                    "type": "string",
                    "description": "The file or folder ID from a Google Drive URL or a previous tool result."
                },
                "permanent": {
                    "type": "boolean",
                    "default": false,
                    "description": "If true, permanently deletes the file instead of moving it to trash."
                }
            },
            "required": ["fileId"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let file_id = req_str(&args, "fileId")?.to_string();
            let permanent = opt_bool(&args, "permanent", false);

            tracing::info!(
                "Deleting file {file_id} {}",
                if permanent { "(permanent)" } else { "(to trash)" }
            );

            let drive = ctx.google().drive();
            let map_err = |e: crate::google::GoogleApiError| {
                tracing::error!("Error deleting file: {}", e.message);
                if e.status == Some(404) {
                    ToolError::user("File not found. Check the file ID.")
                } else if e.status == Some(403) {
                    ToolError::user(
                        "Permission denied. Make sure you have delete access to this file.",
                    )
                } else {
                    ToolError::user(format!("Failed to delete file: {}", e.message))
                }
            };

            let file_info = drive
                .files_get(
                    &file_id,
                    &[
                        ("fields", "name,mimeType".to_string()),
                        ("supportsAllDrives", "true".to_string()),
                    ],
                )
                .await
                .map_err(map_err)?;

            let file_name = file_info
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let is_folder = file_info.get("mimeType").and_then(|v| v.as_str())
                == Some("application/vnd.google-apps.folder");
            let kind = if is_folder { "folder" } else { "file" };

            if permanent {
                drive
                    .files_delete(&file_id, &[("supportsAllDrives", "true".to_string())])
                    .await
                    .map_err(map_err)?;

                pretty_json(&json!({
                    "success": true,
                    "action": "permanently_deleted",
                    "fileId": file_id,
                    "fileName": file_name,
                    "type": kind,
                    "message": format!("Permanently deleted {kind} \"{file_name}\".")
                }))
            } else {
                drive
                    .files_update(
                        &file_id,
                        &[("supportsAllDrives", "true".to_string())],
                        &json!({ "trashed": true }),
                    )
                    .await
                    .map_err(map_err)?;

                pretty_json(&json!({
                    "success": true,
                    "action": "trashed",
                    "fileId": file_id,
                    "fileName": file_name,
                    "type": kind,
                    "message": format!("Moved {kind} \"{file_name}\" to trash. It can be restored from the trash.")
                }))
            }
        },
    );
}

pub fn register_create_document(registry: &mut ToolRegistry) {
    registry.add(
        "createDocument",
        "Creates a new empty Google Document. Optionally places it in a specific folder and adds initial text content. For a native Markdown (.md) file instead, use createMarkdownFile.",
        json!({
            "type": "object",
            "properties": {
                "title": {
                    "type": "string",
                    "minLength": 1,
                    "description": "Title for the new document."
                },
                "parentFolderId": {
                    "type": "string",
                    "description": "ID of folder where document should be created. If not provided, creates in Drive root."
                },
                "initialContent": {
                    "type": "string",
                    "description": "Initial content to add to the document. By default, markdown syntax is converted to formatted Google Docs content (headings, bold, italic, links, lists, etc.)."
                },
                "contentFormat": {
                    "type": "string",
                    "enum": ["markdown", "raw"],
                    "default": "markdown",
                    "description": "How to interpret initialContent. 'markdown' (default) converts markdown to formatted Google Docs content. 'raw' inserts the text as-is without any conversion."
                }
            },
            "required": ["title"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let title = req_non_empty_str(&args, "title")?.to_string();
            let parent_folder_id = opt_str(&args, "parentFolderId")
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let initial_content = opt_str(&args, "initialContent")
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let content_format =
                opt_enum(&args, "contentFormat", "markdown", &["markdown", "raw"])?.to_string();

            tracing::info!("Creating new document \"{title}\"");

            let mut document_metadata = json!({
                "name": title,
                "mimeType": "application/vnd.google-apps.document",
            });
            if let Some(ref pid) = parent_folder_id {
                document_metadata["parents"] = json!([pid]);
            }

            let document = ctx
                .google()
                .drive()
                .files_create(
                    &[
                        ("fields", "id,name,webViewLink".to_string()),
                        ("supportsAllDrives", "true".to_string()),
                    ],
                    &document_metadata,
                )
                .await
                .map_err(|e| {
                    tracing::error!("Error creating document: {}", e.message);
                    if e.status == Some(404) {
                        ToolError::user("Parent folder not found. Check the folder ID.")
                    } else if e.status == Some(403) {
                        ToolError::user(
                            "Permission denied. Make sure you have write access to the destination folder.",
                        )
                    } else {
                        ToolError::user(format!("Failed to create document: {}", e.message))
                    }
                })?;

            let doc_id = document
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let doc_name = document
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let doc_url = document
                .get("webViewLink")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();

            // NOTE: the Drive file already exists at this point, so the doc is created
            // *empty* and content is a second API call. If that second call fails we must
            // NOT report success — surface the failure loudly with id/url so the caller
            // can append to the existing doc instead of creating a duplicate.
            let mut content_inserted = false;
            if let Some(ref content) = initial_content {
                let docs = ctx.google().docs();
                let insert_res: Result<(), String> = if content_format == "raw" {
                    docs.batch_update(
                        &doc_id,
                        &[json!({
                            "insertText": {
                                "location": { "index": 1 },
                                "text": content,
                            }
                        })],
                        None,
                    )
                    .await
                    .map(|_| ())
                    .map_err(|e| e.message)
                } else {
                    insert_markdown(
                        &docs,
                        &doc_id,
                        content,
                        InsertMarkdownOptions {
                            start_index: Some(1),
                            tab_id: None,
                            first_heading_as_title: true,
                            suggest_mode: false,
                        },
                    )
                    .await
                    .map(|res| {
                        tracing::info!("{}", format_insert_result(&res));
                    })
                    .map_err(|e| e.to_string())
                };

                if let Err(detail) = insert_res {
                    tracing::error!(
                        "Document created but failed to add initial content: {detail}"
                    );
                    return Err(ToolError::user(format!(
                        "Document \"{doc_name}\" was created (id: {doc_id}, url: {doc_url}) \
                         but inserting the initial content FAILED, so it is currently EMPTY. \
                         Append the content to this existing document (do not create a new one). \
                         Underlying error: {detail}"
                    )));
                }
                content_inserted = true;
            }

            let mut out = Map::new();
            insert_if_present(&mut out, "id", document.get("id"));
            insert_if_present(&mut out, "name", document.get("name"));
            insert_if_present(&mut out, "url", document.get("webViewLink"));
            out.insert("contentInserted".to_string(), Value::Bool(content_inserted));
            pretty_json(&Value::Object(out))
        },
    );
}

pub fn register_create_document_from_template(registry: &mut ToolRegistry) {
    registry.add(
        "createDocumentFromTemplate",
        "Creates a new document by copying an existing template and optionally replacing placeholder text. Provide key-value pairs in the replacements parameter to substitute template variables.",
        json!({
            "type": "object",
            "properties": {
                "templateId": {
                    "type": "string",
                    "description": "ID of the template document to copy from."
                },
                "newTitle": {
                    "type": "string",
                    "minLength": 1,
                    "description": "Title for the new document."
                },
                "parentFolderId": {
                    "type": "string",
                    "description": "ID of folder where document should be created. If not provided, creates in Drive root."
                },
                "replacements": {
                    "type": "object",
                    "additionalProperties": { "type": "string" },
                    "description": "Key-value pairs for text replacements in the template (e.g., {\"{{NAME}}\": \"John Doe\", \"{{DATE}}\": \"2024-01-01\"})."
                }
            },
            "required": ["templateId", "newTitle"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let template_id = req_str(&args, "templateId")?.to_string();
            let new_title = req_non_empty_str(&args, "newTitle")?.to_string();
            let parent_folder_id = opt_str(&args, "parentFolderId")
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);

            let replacements: Vec<(String, String)> = match args.get("replacements") {
                None | Some(Value::Null) => Vec::new(),
                Some(Value::Object(map)) => {
                    let mut pairs = Vec::with_capacity(map.len());
                    for (k, v) in map {
                        let rep = v.as_str().ok_or_else(|| {
                            ToolError::user(format!(
                                "Replacement value for '{k}' must be a string."
                            ))
                        })?;
                        pairs.push((k.clone(), rep.to_string()));
                    }
                    pairs
                }
                Some(_) => {
                    return Err(ToolError::user(
                        "Parameter 'replacements' must be an object mapping strings to strings.",
                    ));
                }
            };

            tracing::info!(
                "Creating document from template {template_id} with title \"{new_title}\""
            );

            let mut copy_metadata = json!({ "name": new_title });
            if let Some(ref pid) = parent_folder_id {
                copy_metadata["parents"] = json!([pid]);
            }

            let document = ctx
                .google()
                .drive()
                .files_copy(
                    &template_id,
                    &[
                        ("fields", "id,name,webViewLink".to_string()),
                        ("supportsAllDrives", "true".to_string()),
                    ],
                    &copy_metadata,
                )
                .await
                .map_err(|e| {
                    tracing::error!("Error creating document from template: {}", e.message);
                    if e.status == Some(404) {
                        ToolError::user(
                            "Template document or parent folder not found. Check the IDs.",
                        )
                    } else if e.status == Some(403) {
                        ToolError::user(
                            "Permission denied. Make sure you have read access to the template and write access to the destination folder.",
                        )
                    } else {
                        ToolError::user(format!(
                            "Failed to create document from template: {}",
                            e.message
                        ))
                    }
                })?;

            let doc_id = document
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let doc_name = document
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let doc_url = document
                .get("webViewLink")
                .and_then(|v| v.as_str())
                .unwrap_or("");

            let mut result = format!(
                "Successfully created document \"{doc_name}\" from template (ID: {doc_id})\nView Link: {doc_url}"
            );

            if !replacements.is_empty() {
                let requests: Vec<Value> = replacements
                    .iter()
                    .map(|(search_text, replace_text)| {
                        json!({
                            "replaceAllText": {
                                "containsText": {
                                    "text": search_text,
                                    "matchCase": false
                                },
                                "replaceText": replace_text
                            }
                        })
                    })
                    .collect();

                match ctx
                    .google()
                    .docs()
                    .batch_update(&doc_id, &requests, None)
                    .await
                {
                    Ok(_) => {
                        let count = replacements.len();
                        let suffix = if count != 1 { "s" } else { "" };
                        result.push_str(&format!(
                            "\n\nApplied {count} text replacement{suffix} to the document."
                        ));
                    }
                    Err(e) => {
                        tracing::warn!(
                            "Document created but failed to apply replacements: {}",
                            e.message
                        );
                        result.push_str(
                            "\n\nDocument created but failed to apply text replacements. You can make changes manually.",
                        );
                    }
                }
            }

            Ok(result)
        },
    );
}

pub fn register_set_file_permission(registry: &mut ToolRegistry) {
    registry.add(
        "setFilePermission",
        "Sets a sharing permission on a Drive file or folder. Common case: type='anyone' with role='reader' enables 'anyone with the link can view'. Use type='user' with emailAddress to grant a specific person access. Returns the created permission record.",
        json!({
            "type": "object",
            "properties": {
                "fileId": {
                    "type": "string",
                    "description": "The file or folder ID from a Drive URL or a previous tool result."
                },
                "role": {
                    "type": "string",
                    "enum": ["reader", "commenter", "writer"],
                    "description": "Access level granted. \"reader\" = view only, \"commenter\" = view + comment, \"writer\" = full edit."
                },
                "type": {
                    "type": "string",
                    "enum": ["user", "group", "domain", "anyone"],
                    "description": "Who this permission applies to. \"anyone\" means anyone with the link (combine with allowFileDiscovery=false to keep it unlisted)."
                },
                "emailAddress": {
                    "type": "string",
                    "description": "Required when type is 'user' or 'group'."
                },
                "domain": {
                    "type": "string",
                    "description": "Required when type is 'domain'."
                },
                "sendNotificationEmail": {
                    "type": "boolean",
                    "description": "If true, Google sends a notification email when granting access to a user or group. Defaults to false."
                },
                "allowFileDiscovery": {
                    "type": "boolean",
                    "description": "Only relevant for type='anyone' or 'domain'. If true, the file is discoverable via search; if false (default), only people with the direct link can find it."
                }
            },
            "required": ["fileId", "role", "type"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let file_id = req_str(&args, "fileId")?.to_string();
            let role = req_enum(&args, "role", &["reader", "commenter", "writer"])?.to_string();
            let perm_type =
                req_enum(&args, "type", &["user", "group", "domain", "anyone"])?.to_string();
            let email_address = opt_str(&args, "emailAddress")
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let domain = opt_str(&args, "domain")
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let send_notification_email = opt_bool(&args, "sendNotificationEmail", false);
            let allow_file_discovery = args.get("allowFileDiscovery").and_then(|v| v.as_bool());

            tracing::info!("Setting {perm_type}/{role} permission on file {file_id}");

            if (perm_type == "user" || perm_type == "group") && email_address.is_none() {
                return Err(ToolError::user(format!(
                    "emailAddress is required when type is \"{perm_type}\"."
                )));
            }
            if perm_type == "domain" && domain.is_none() {
                return Err(ToolError::user(
                    "domain is required when type is \"domain\".",
                ));
            }

            let mut body = json!({
                "role": role,
                "type": perm_type,
            });
            if let Some(ref email) = email_address {
                body["emailAddress"] = json!(email);
            }
            if let Some(ref dom) = domain {
                body["domain"] = json!(dom);
            }
            if let Some(discoverable) = allow_file_discovery {
                body["allowFileDiscovery"] = json!(discoverable);
            }

            let response = ctx
                .google()
                .drive()
                .permissions_create(
                    &file_id,
                    &[
                        ("sendNotificationEmail", send_notification_email.to_string()),
                        ("supportsAllDrives", "true".to_string()),
                        (
                            "fields",
                            "id,type,role,emailAddress,domain,allowFileDiscovery".to_string(),
                        ),
                    ],
                    &body,
                )
                .await
                .map_err(|e| {
                    tracing::error!("Error setting permission: {}", e.message);
                    if e.status == Some(404) {
                        ToolError::user("File not found. Check the file ID.")
                    } else if e.status == Some(403) {
                        ToolError::user(
                            "Permission denied. You may not have rights to share this file, or the requested permission conflicts with org policy.",
                        )
                    } else {
                        ToolError::user(format!("Failed to set permission: {}", e.message))
                    }
                })?;

            pretty_json(&response)
        },
    );
}
