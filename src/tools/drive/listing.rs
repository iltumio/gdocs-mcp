use serde_json::{Map, Value, json};

use crate::drive_query::escape_drive_query;
use crate::error::ToolError;
use crate::mcp::{ToolContext, ToolRegistry};
use crate::types::document_id_prop;

use super::{
    insert_if_present, opt_bool, opt_enum, opt_i64_in_range, opt_str, owner_display_name,
    parse_iso_date_to_utc, parse_size_number, pretty_json, req_non_empty_str, req_str,
    resolve_mime_shortcut,
};

pub fn register_list_documents(registry: &mut ToolRegistry) {
    registry.add(
        "listDocuments",
        "Lists Google Documents in your Drive, optionally filtered by name or content. Use modifiedAfter to find recently changed documents.",
        json!({
            "type": "object",
            "properties": {
                "maxResults": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 100,
                    "default": 20,
                    "description": "Maximum number of documents to return (1-100)."
                },
                "query": {
                    "type": "string",
                    "description": "Search query to filter documents by name or content."
                },
                "orderBy": {
                    "type": "string",
                    "enum": ["name", "modifiedTime", "createdTime"],
                    "default": "modifiedTime",
                    "description": "Sort order for results."
                },
                "modifiedAfter": {
                    "type": "string",
                    "description": "Only return documents modified after this date (ISO 8601 format, e.g., \"2024-01-01\")."
                }
            },
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let max_results = opt_i64_in_range(&args, "maxResults", 20, 1, 100)?;
            let query_term = opt_str(&args, "query")
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let order_by = opt_enum(
                &args,
                "orderBy",
                "modifiedTime",
                &["name", "modifiedTime", "createdTime"],
            )?
            .to_string();
            let modified_after = opt_str(&args, "modifiedAfter")
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);

            tracing::info!(
                "Listing Google Docs. Query: {}, Max: {}, Order: {}",
                query_term.as_deref().unwrap_or("none"),
                max_results,
                order_by
            );

            let mut query_string =
                "mimeType='application/vnd.google-apps.document' and trashed=false".to_string();
            if let Some(ref q) = query_term {
                let escaped = escape_drive_query(q);
                query_string.push_str(&format!(
                    " and (name contains '{escaped}' or fullText contains '{escaped}')"
                ));
            }
            if let Some(ref after) = modified_after {
                let cutoff = parse_iso_date_to_utc(after)?;
                query_string.push_str(&format!(
                    " and modifiedTime > '{}'",
                    escape_drive_query(&cutoff)
                ));
            }

            let mut params = vec![
                ("q", query_string),
                ("pageSize", max_results.to_string()),
                (
                    "fields",
                    "files(id,name,modifiedTime,createdTime,size,webViewLink,owners(displayName,emailAddress))"
                        .to_string(),
                ),
                ("supportsAllDrives", "true".to_string()),
                ("includeItemsFromAllDrives", "true".to_string()),
            ];
            // Drive rejects `orderBy` when `q` contains a `fullText` clause.
            if query_term.is_none() {
                params.push(("orderBy", order_by));
            }

            let response = ctx.google().drive().files_list(&params).await.map_err(|e| {
                tracing::error!("Error listing Google Docs: {}", e.message);
                if e.status == Some(403) {
                    ToolError::user(
                        "Permission denied. Make sure you have granted Google Drive access to the application.",
                    )
                } else {
                    ToolError::user(format!("Failed to list documents: {}", e.message))
                }
            })?;

            let files = response
                .get("files")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();

            let documents: Vec<Value> = files
                .iter()
                .map(|file| {
                    let mut obj = Map::new();
                    insert_if_present(&mut obj, "id", file.get("id"));
                    insert_if_present(&mut obj, "name", file.get("name"));
                    insert_if_present(&mut obj, "modifiedTime", file.get("modifiedTime"));
                    obj.insert("owner".to_string(), owner_display_name(file));
                    insert_if_present(&mut obj, "url", file.get("webViewLink"));
                    Value::Object(obj)
                })
                .collect();

            pretty_json(&json!({ "documents": documents }))
        },
    );
}

pub fn register_search_documents(registry: &mut ToolRegistry) {
    registry.add(
        "searchDocuments",
        "Searches for documents by name, content, or both. Use listDocuments for browsing and this tool for targeted queries.",
        json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "minLength": 1,
                    "description": "Search term to find in document names or content."
                },
                "searchIn": {
                    "type": "string",
                    "enum": ["name", "content", "both"],
                    "default": "both",
                    "description": "Where to search: document names, content, or both."
                },
                "maxResults": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 50,
                    "default": 10,
                    "description": "Maximum number of results to return."
                },
                "modifiedAfter": {
                    "type": "string",
                    "description": "Only return documents modified after this date (ISO 8601 format, e.g., \"2024-01-01\")."
                }
            },
            "required": ["query"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let query_term = req_non_empty_str(&args, "query")?.to_string();
            let search_in = opt_enum(&args, "searchIn", "both", &["name", "content", "both"])?
                .to_string();
            let max_results = opt_i64_in_range(&args, "maxResults", 10, 1, 50)?;
            let modified_after = opt_str(&args, "modifiedAfter")
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);

            tracing::info!("Searching Google Docs for: \"{query_term}\" in {search_in}");

            let mut query_string =
                "mimeType='application/vnd.google-apps.document' and trashed=false".to_string();
            let escaped = escape_drive_query(&query_term);
            match search_in.as_str() {
                "name" => query_string.push_str(&format!(" and name contains '{escaped}'")),
                "content" => query_string.push_str(&format!(" and fullText contains '{escaped}'")),
                _ => query_string.push_str(&format!(
                    " and (name contains '{escaped}' or fullText contains '{escaped}')"
                )),
            }

            if let Some(ref after) = modified_after {
                query_string.push_str(&format!(
                    " and modifiedTime > '{}'",
                    escape_drive_query(after)
                ));
            }

            let mut params = vec![
                ("q", query_string),
                ("pageSize", max_results.to_string()),
                (
                    "fields",
                    "files(id,name,modifiedTime,createdTime,webViewLink,owners(displayName),parents)"
                        .to_string(),
                ),
                ("supportsAllDrives", "true".to_string()),
                ("includeItemsFromAllDrives", "true".to_string()),
            ];
            // Drive rejects `orderBy` when `q` contains a `fullText` clause —
            // only the "name" search mode avoids fullText.
            if search_in == "name" {
                params.push(("orderBy", "modifiedTime desc".to_string()));
            }

            let response = ctx.google().drive().files_list(&params).await.map_err(|e| {
                tracing::error!("Error searching Google Docs: {}", e.message);
                if e.status == Some(403) {
                    ToolError::user(
                        "Permission denied. Make sure you have granted Google Drive access to the application.",
                    )
                } else {
                    ToolError::user(format!("Failed to search documents: {}", e.message))
                }
            })?;

            let files = response
                .get("files")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();

            let documents: Vec<Value> = files
                .iter()
                .map(|file| {
                    let mut obj = Map::new();
                    insert_if_present(&mut obj, "id", file.get("id"));
                    insert_if_present(&mut obj, "name", file.get("name"));
                    insert_if_present(&mut obj, "modifiedTime", file.get("modifiedTime"));
                    obj.insert("owner".to_string(), owner_display_name(file));
                    insert_if_present(&mut obj, "url", file.get("webViewLink"));
                    Value::Object(obj)
                })
                .collect();

            pretty_json(&json!({ "documents": documents }))
        },
    );
}

pub fn register_list_drive_files(registry: &mut ToolRegistry) {
    registry.add(
        "listDriveFiles",
        "Lists files across Google Drive with optional filtering by type, folder, and ownership. Unlike listDocuments (which only returns Google Docs), this tool works with all file types (Sheets, PDFs, images, folders, etc.) and supports sort direction and size-based ordering. Use mimeType shortcuts: \"document\", \"spreadsheet\", \"presentation\", \"folder\", \"form\", \"pdf\", \"zip\" or pass any full MIME type string.",
        json!({
            "type": "object",
            "properties": {
                "maxResults": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 100,
                    "default": 20,
                    "description": "Maximum number of files to return (1-100)."
                },
                "mimeType": {
                    "type": "string",
                    "description": "Filter by file type. Shortcuts: \"document\", \"spreadsheet\", \"presentation\", \"folder\", \"form\", \"pdf\", \"zip\". Or pass a full MIME type (e.g. \"image/png\")."
                },
                "folderId": {
                    "type": "string",
                    "description": "Only return files directly inside this folder. Use \"root\" for the top-level Drive. Omit to search across all folders."
                },
                "orderBy": {
                    "type": "string",
                    "enum": ["name", "modifiedTime", "createdTime", "quotaBytesUsed"],
                    "default": "modifiedTime",
                    "description": "Field to sort results by. \"quotaBytesUsed\" sorts by file size (note: Google-native files report 0)."
                },
                "sortDirection": {
                    "type": "string",
                    "enum": ["asc", "desc"],
                    "default": "desc",
                    "description": "Sort direction: \"asc\" for oldest/smallest first, \"desc\" for newest/largest first."
                },
                "ownedByMe": {
                    "type": "boolean",
                    "description": "If true, only return files owned by the authenticated user."
                },
                "sharedWithMe": {
                    "type": "boolean",
                    "description": "If true, only return files shared with the authenticated user (excludes files they own). Cannot be combined with ownedByMe."
                },
                "modifiedAfter": {
                    "type": "string",
                    "description": "Only return files modified after this date (ISO 8601 format, e.g. \"2024-01-01\")."
                }
            },
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let owned_by_me = opt_bool(&args, "ownedByMe", false);
            let shared_with_me = opt_bool(&args, "sharedWithMe", false);
            if owned_by_me && shared_with_me {
                return Err(ToolError::user(
                    "ownedByMe and sharedWithMe cannot both be true.",
                ));
            }

            let max_results = opt_i64_in_range(&args, "maxResults", 20, 1, 100)?;
            let mime_type = opt_str(&args, "mimeType")
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let folder_id = opt_str(&args, "folderId")
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let order_by = opt_enum(
                &args,
                "orderBy",
                "modifiedTime",
                &["name", "modifiedTime", "createdTime", "quotaBytesUsed"],
            )?
            .to_string();
            let sort_direction =
                opt_enum(&args, "sortDirection", "desc", &["asc", "desc"])?.to_string();
            let modified_after = opt_str(&args, "modifiedAfter")
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);

            tracing::info!(
                "Listing Drive files. mimeType={}, folder={}, orderBy={} {}, ownedByMe={}, sharedWithMe={}",
                mime_type.as_deref().unwrap_or("any"),
                folder_id.as_deref().unwrap_or("all"),
                order_by,
                sort_direction,
                owned_by_me,
                shared_with_me
            );

            let mut conditions = vec!["trashed=false".to_string()];

            if let Some(ref mt) = mime_type {
                let resolved = resolve_mime_shortcut(mt);
                conditions.push(format!("mimeType='{}'", escape_drive_query(resolved)));
            }
            if let Some(ref fid) = folder_id {
                conditions.push(format!("'{}' in parents", escape_drive_query(fid)));
            }
            if owned_by_me {
                conditions.push("'me' in owners".to_string());
            } else if shared_with_me {
                conditions.push("sharedWithMe=true".to_string());
            }
            if let Some(ref after) = modified_after {
                let cutoff = parse_iso_date_to_utc(after)?;
                conditions.push(format!("modifiedTime > '{}'", escape_drive_query(&cutoff)));
            }

            let query_string = conditions.join(" and ");
            let order_by_param = if sort_direction == "desc" {
                format!("{order_by} desc")
            } else {
                order_by
            };

            let params = vec![
                ("q", query_string),
                ("pageSize", max_results.to_string()),
                ("orderBy", order_by_param),
                (
                    "fields",
                    "files(id,name,mimeType,size,modifiedTime,createdTime,webViewLink,owners(displayName,emailAddress))"
                        .to_string(),
                ),
                ("supportsAllDrives", "true".to_string()),
                ("includeItemsFromAllDrives", "true".to_string()),
            ];

            let response = ctx.google().drive().files_list(&params).await.map_err(|e| {
                tracing::error!("Error listing Drive files: {}", e.message);
                if e.status == Some(403) {
                    ToolError::user(
                        "Permission denied. Make sure you have granted Google Drive access to the application.",
                    )
                } else {
                    ToolError::user(format!("Failed to list files: {}", e.message))
                }
            })?;

            let raw_files = response
                .get("files")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();

            let files: Vec<Value> = raw_files
                .iter()
                .map(|file| {
                    let mut obj = Map::new();
                    insert_if_present(&mut obj, "id", file.get("id"));
                    insert_if_present(&mut obj, "name", file.get("name"));
                    insert_if_present(&mut obj, "mimeType", file.get("mimeType"));
                    obj.insert("size".to_string(), parse_size_number(file.get("size")));
                    insert_if_present(&mut obj, "modifiedTime", file.get("modifiedTime"));
                    insert_if_present(&mut obj, "createdTime", file.get("createdTime"));
                    obj.insert("owner".to_string(), owner_display_name(file));
                    insert_if_present(&mut obj, "url", file.get("webViewLink"));
                    Value::Object(obj)
                })
                .collect();

            let total = files.len();
            pretty_json(&json!({ "files": files, "total": total }))
        },
    );
}

pub fn register_search_drive_files(registry: &mut ToolRegistry) {
    registry.add(
        "searchDriveFiles",
        "Searches across all file types in Google Drive by name or content. Unlike searchDocuments (which only searches Google Docs), this tool finds Sheets, PDFs, presentations, folders, and any other Drive file. Supports filtering by MIME type, scoping to a specific folder subtree, controllable sort order, and pagination via pageToken.",
        json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "minLength": 1,
                    "description": "Search term to find in file names or content."
                },
                "searchIn": {
                    "type": "string",
                    "enum": ["name", "content", "both"],
                    "default": "both",
                    "description": "Where to search: \"name\" matches file titles only, \"content\" searches inside files, \"both\" searches names and content (default)."
                },
                "mimeType": {
                    "type": "string",
                    "description": "Restrict search to a specific file type. Shortcuts: \"document\", \"spreadsheet\", \"presentation\", \"folder\", \"form\", \"pdf\", \"zip\". Or pass a full MIME type string."
                },
                "folderId": {
                    "type": "string",
                    "description": "Restrict search to files inside this folder (and its subfolders). Use \"root\" for the top-level Drive. Omit to search all of Drive."
                },
                "orderBy": {
                    "type": "string",
                    "enum": ["name", "modifiedTime", "createdTime"],
                    "default": "modifiedTime",
                    "description": "Field to sort results by."
                },
                "sortDirection": {
                    "type": "string",
                    "enum": ["asc", "desc"],
                    "default": "desc",
                    "description": "Sort direction: \"asc\" for oldest first, \"desc\" for newest first (default)."
                },
                "maxResults": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 100,
                    "default": 10,
                    "description": "Maximum number of results to return per page (1-100)."
                },
                "modifiedAfter": {
                    "type": "string",
                    "description": "Only return files modified after this date (ISO 8601 format, e.g. \"2024-01-01\")."
                },
                "pageToken": {
                    "type": "string",
                    "description": "Pagination token from a previous searchDriveFiles response. Pass this to retrieve the next page of results."
                }
            },
            "required": ["query"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let query_term = req_non_empty_str(&args, "query")?.to_string();
            let search_in = opt_enum(&args, "searchIn", "both", &["name", "content", "both"])?
                .to_string();
            let mime_type = opt_str(&args, "mimeType")
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let folder_id = opt_str(&args, "folderId")
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let order_by = opt_enum(
                &args,
                "orderBy",
                "modifiedTime",
                &["name", "modifiedTime", "createdTime"],
            )?
            .to_string();
            let sort_direction =
                opt_enum(&args, "sortDirection", "desc", &["asc", "desc"])?.to_string();
            let max_results = opt_i64_in_range(&args, "maxResults", 10, 1, 100)?;
            let modified_after = opt_str(&args, "modifiedAfter")
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let page_token = opt_str(&args, "pageToken")
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);

            tracing::info!(
                "Searching Drive files for: \"{query_term}\" in {search_in}, mimeType={}, folder={}, orderBy={order_by} {sort_direction}",
                mime_type.as_deref().unwrap_or("any"),
                folder_id.as_deref().unwrap_or("all")
            );

            let mut conditions = vec!["trashed=false".to_string()];
            let escaped = escape_drive_query(&query_term);
            match search_in.as_str() {
                "name" => conditions.push(format!("name contains '{escaped}'")),
                "content" => conditions.push(format!("fullText contains '{escaped}'")),
                _ => conditions.push(format!(
                    "(name contains '{escaped}' or fullText contains '{escaped}')"
                )),
            }

            if let Some(ref mt) = mime_type {
                let resolved = resolve_mime_shortcut(mt);
                conditions.push(format!("mimeType='{}'", escape_drive_query(resolved)));
            }
            if let Some(ref fid) = folder_id {
                conditions.push(format!("'{}' in ancestors", escape_drive_query(fid)));
            }
            if let Some(ref after) = modified_after {
                let cutoff = parse_iso_date_to_utc(after)?;
                conditions.push(format!("modifiedTime > '{}'", escape_drive_query(&cutoff)));
            }

            let query_string = conditions.join(" and ");
            let order_by_param = if sort_direction == "desc" {
                format!("{order_by} desc")
            } else {
                order_by
            };
            let includes_full_text = search_in != "name";

            let mut params = vec![
                ("q", query_string),
                ("pageSize", max_results.to_string()),
                (
                    "fields",
                    "nextPageToken,files(id,name,mimeType,size,modifiedTime,createdTime,webViewLink,owners(displayName,emailAddress),parents)"
                        .to_string(),
                ),
                ("supportsAllDrives", "true".to_string()),
                ("includeItemsFromAllDrives", "true".to_string()),
            ];
            if !includes_full_text {
                params.push(("orderBy", order_by_param));
            }
            if let Some(token) = page_token {
                params.push(("pageToken", token));
            }

            let response = ctx.google().drive().files_list(&params).await.map_err(|e| {
                tracing::error!("Error searching Drive files: {}", e.message);
                if e.status == Some(403) {
                    ToolError::user(
                        "Permission denied. Make sure you have granted Google Drive access to the application.",
                    )
                } else {
                    ToolError::user(format!("Failed to search files: {}", e.message))
                }
            })?;

            let raw_files = response
                .get("files")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();

            let files: Vec<Value> = raw_files
                .iter()
                .map(|file| {
                    let mut obj = Map::new();
                    insert_if_present(&mut obj, "id", file.get("id"));
                    insert_if_present(&mut obj, "name", file.get("name"));
                    insert_if_present(&mut obj, "mimeType", file.get("mimeType"));
                    obj.insert("size".to_string(), parse_size_number(file.get("size")));
                    insert_if_present(&mut obj, "modifiedTime", file.get("modifiedTime"));
                    insert_if_present(&mut obj, "createdTime", file.get("createdTime"));
                    obj.insert("owner".to_string(), owner_display_name(file));
                    insert_if_present(&mut obj, "url", file.get("webViewLink"));
                    Value::Object(obj)
                })
                .collect();

            let mut result = Map::new();
            let total = files.len();
            result.insert("files".to_string(), Value::Array(files));
            result.insert("total".to_string(), json!(total));
            if let Some(next_token) = response
                .get("nextPageToken")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                result.insert(
                    "nextPageToken".to_string(),
                    Value::String(next_token.to_string()),
                );
                result.insert("hasMore".to_string(), Value::Bool(true));
            } else {
                result.insert("hasMore".to_string(), Value::Bool(false));
            }

            pretty_json(&Value::Object(result))
        },
    );
}

pub fn register_get_document_info(registry: &mut ToolRegistry) {
    registry.add(
        "getDocumentInfo",
        "Gets metadata about a document including its name, owner, sharing status, and modification history.",
        json!({
            "type": "object",
            "properties": {
                "documentId": document_id_prop()
            },
            "required": ["documentId"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let document_id = req_str(&args, "documentId")?.to_string();
            tracing::info!("Getting info for document: {document_id}");

            let params = [
                (
                    "fields",
                    "id,name,description,mimeType,size,createdTime,modifiedTime,webViewLink,owners(displayName,emailAddress),lastModifyingUser(displayName,emailAddress),shared,parents,version"
                        .to_string(),
                ),
                ("supportsAllDrives", "true".to_string()),
            ];

            let file = ctx
                .google()
                .drive()
                .files_get(&document_id, &params)
                .await
                .map_err(|e| {
                    tracing::error!("Error getting document info: {}", e.message);
                    if e.status == Some(404) {
                        ToolError::user(format!("Document not found (ID: {document_id})."))
                    } else if e.status == Some(403) {
                        ToolError::user(
                            "Permission denied. Make sure you have access to this document.",
                        )
                    } else {
                        ToolError::user(format!("Failed to get document info: {}", e.message))
                    }
                })?;

            if file.is_null() {
                return Err(ToolError::user(format!(
                    "Document with ID {document_id} not found."
                )));
            }

            let last_modifying_user = match file
                .get("lastModifyingUser")
                .and_then(|u| u.get("displayName"))
                .and_then(|d| d.as_str())
                .filter(|s| !s.is_empty())
            {
                Some(name) => Value::String(name.to_string()),
                None => Value::Null,
            };

            let description = match file
                .get("description")
                .and_then(|d| d.as_str())
                .filter(|s| !s.is_empty())
            {
                Some(desc) => Value::String(desc.to_string()),
                None => Value::Null,
            };

            let mut info = Map::new();
            insert_if_present(&mut info, "id", file.get("id"));
            insert_if_present(&mut info, "name", file.get("name"));
            insert_if_present(&mut info, "mimeType", file.get("mimeType"));
            insert_if_present(&mut info, "createdTime", file.get("createdTime"));
            insert_if_present(&mut info, "modifiedTime", file.get("modifiedTime"));
            info.insert("owner".to_string(), owner_display_name(&file));
            info.insert("lastModifyingUser".to_string(), last_modifying_user);
            info.insert(
                "shared".to_string(),
                Value::Bool(file.get("shared").and_then(|v| v.as_bool()).unwrap_or(false)),
            );
            insert_if_present(&mut info, "url", file.get("webViewLink"));
            info.insert("description".to_string(), description);

            pretty_json(&Value::Object(info))
        },
    );
}

pub fn register_list_folder_contents(registry: &mut ToolRegistry) {
    registry.add(
        "listFolderContents",
        "Lists files and subfolders within a Drive folder. Use folderId='root' to browse the top-level of the Drive.",
        json!({
            "type": "object",
            "properties": {
                "folderId": {
                    "type": "string",
                    "description": "ID of the folder to list contents of. Use \"root\" for the root Drive folder."
                },
                "includeSubfolders": {
                    "type": "boolean",
                    "default": true,
                    "description": "Whether to include subfolders in results."
                },
                "includeFiles": {
                    "type": "boolean",
                    "default": true,
                    "description": "Whether to include files in results."
                },
                "maxResults": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 100,
                    "default": 50,
                    "description": "Maximum number of items to return."
                }
            },
            "required": ["folderId"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let folder_id = req_str(&args, "folderId")?.to_string();
            let include_subfolders = opt_bool(&args, "includeSubfolders", true);
            let include_files = opt_bool(&args, "includeFiles", true);
            let max_results = opt_i64_in_range(&args, "maxResults", 50, 1, 100)?;

            tracing::info!("Listing contents of folder: {folder_id}");

            if !include_subfolders && !include_files {
                return Err(ToolError::user(
                    "At least one of includeSubfolders or includeFiles must be true.",
                ));
            }

            let mut query_string = format!(
                "'{}' in parents and trashed=false",
                escape_drive_query(&folder_id)
            );
            if !include_subfolders {
                query_string.push_str(" and mimeType!='application/vnd.google-apps.folder'");
            } else if !include_files {
                query_string.push_str(" and mimeType='application/vnd.google-apps.folder'");
            }

            let params = [
                ("q", query_string),
                ("pageSize", max_results.to_string()),
                ("orderBy", "folder,name".to_string()),
                (
                    "fields",
                    "files(id,name,mimeType,size,modifiedTime,webViewLink,owners(displayName))"
                        .to_string(),
                ),
                ("supportsAllDrives", "true".to_string()),
                ("includeItemsFromAllDrives", "true".to_string()),
            ];

            let response = ctx.google().drive().files_list(&params).await.map_err(|e| {
                tracing::error!("Error listing folder contents: {}", e.message);
                if e.status == Some(404) {
                    ToolError::user("Folder not found. Check the folder ID.")
                } else if e.status == Some(403) {
                    ToolError::user("Permission denied. Make sure you have access to this folder.")
                } else {
                    ToolError::user(format!("Failed to list folder contents: {}", e.message))
                }
            })?;

            let items = response
                .get("files")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();

            let mut folders = Vec::new();
            let mut files = Vec::new();
            for item in &items {
                let is_folder = item.get("mimeType").and_then(|v| v.as_str())
                    == Some("application/vnd.google-apps.folder");
                if is_folder {
                    let mut obj = Map::new();
                    insert_if_present(&mut obj, "id", item.get("id"));
                    insert_if_present(&mut obj, "name", item.get("name"));
                    insert_if_present(&mut obj, "modifiedTime", item.get("modifiedTime"));
                    folders.push(Value::Object(obj));
                } else {
                    let mut obj = Map::new();
                    insert_if_present(&mut obj, "id", item.get("id"));
                    insert_if_present(&mut obj, "name", item.get("name"));
                    insert_if_present(&mut obj, "mimeType", item.get("mimeType"));
                    insert_if_present(&mut obj, "modifiedTime", item.get("modifiedTime"));
                    files.push(Value::Object(obj));
                }
            }

            pretty_json(&json!({ "folders": folders, "files": files }))
        },
    );
}

pub fn register_get_folder_info(registry: &mut ToolRegistry) {
    registry.add(
        "getFolderInfo",
        "Gets metadata about a Drive folder including its name, owner, sharing status, and parent folder.",
        json!({
            "type": "object",
            "properties": {
                "folderId": {
                    "type": "string",
                    "description": "ID of the folder to get information about."
                }
            },
            "required": ["folderId"],
            "additionalProperties": false
        }),
        |args: Value, ctx: ToolContext| async move {
            let folder_id = req_str(&args, "folderId")?.to_string();
            tracing::info!("Getting folder info: {folder_id}");

            let params = [
                (
                    "fields",
                    "id,name,description,mimeType,createdTime,modifiedTime,webViewLink,owners(displayName,emailAddress),lastModifyingUser(displayName),shared,parents"
                        .to_string(),
                ),
                ("supportsAllDrives", "true".to_string()),
            ];

            let file = ctx
                .google()
                .drive()
                .files_get(&folder_id, &params)
                .await
                .map_err(|e| {
                    tracing::error!("Error getting folder info: {}", e.message);
                    if e.status == Some(404) {
                        ToolError::user(format!("Folder not found (ID: {folder_id})."))
                    } else if e.status == Some(403) {
                        ToolError::user(
                            "Permission denied. Make sure you have access to this folder.",
                        )
                    } else {
                        ToolError::user(format!("Failed to get folder info: {}", e.message))
                    }
                })?;

            if file.get("mimeType").and_then(|v| v.as_str())
                != Some("application/vnd.google-apps.folder")
            {
                return Err(ToolError::user(
                    "The specified ID does not belong to a folder.",
                ));
            }

            let last_modifying_user = match file
                .get("lastModifyingUser")
                .and_then(|u| u.get("displayName"))
                .and_then(|d| d.as_str())
                .filter(|s| !s.is_empty())
            {
                Some(name) => Value::String(name.to_string()),
                None => Value::Null,
            };

            let description = match file
                .get("description")
                .and_then(|d| d.as_str())
                .filter(|s| !s.is_empty())
            {
                Some(desc) => Value::String(desc.to_string()),
                None => Value::Null,
            };

            let parent_folder_id = match file
                .get("parents")
                .and_then(|p| p.as_array())
                .and_then(|a| a.first())
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
            {
                Some(pid) => Value::String(pid.to_string()),
                None => Value::Null,
            };

            let mut info = Map::new();
            insert_if_present(&mut info, "id", file.get("id"));
            insert_if_present(&mut info, "name", file.get("name"));
            insert_if_present(&mut info, "createdTime", file.get("createdTime"));
            insert_if_present(&mut info, "modifiedTime", file.get("modifiedTime"));
            info.insert("owner".to_string(), owner_display_name(&file));
            info.insert("lastModifyingUser".to_string(), last_modifying_user);
            info.insert(
                "shared".to_string(),
                Value::Bool(file.get("shared").and_then(|v| v.as_bool()).unwrap_or(false)),
            );
            insert_if_present(&mut info, "url", file.get("webViewLink"));
            info.insert("description".to_string(), description);
            info.insert("parentFolderId".to_string(), parent_folder_id);

            pretty_json(&Value::Object(info))
        },
    );
}
