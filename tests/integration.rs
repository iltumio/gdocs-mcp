use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use gdoc_mcp::auth::{AuthProvider, ClientSecrets, StaticTokenProvider};
use gdoc_mcp::google::{GoogleClients, GoogleEndpoints};
use gdoc_mcp::mcp::download_proxy::DownloadProxy;
use gdoc_mcp::mcp::http::{HttpServerState, build_remote_router};
use gdoc_mcp::mcp::oauth_proxy::OAuthProxy;
use gdoc_mcp::mcp::{JsonRpcRequest, ToolContext, ToolRegistry, handle_rpc_request};
use gdoc_mcp::tools::{TOOL_GROUPS, parse_enabled_tool_groups, register_all_tools};
use serde_json::json;
use tower::ServiceExt;

#[test]
fn tool_group_parsing_matches_upstream() {
    let all = parse_enabled_tool_groups(None).unwrap();
    assert_eq!(all.len(), TOOL_GROUPS.len());

    let empty = parse_enabled_tool_groups(Some("   ")).unwrap();
    assert_eq!(empty.len(), TOOL_GROUPS.len());

    let explicit_all = parse_enabled_tool_groups(Some("all")).unwrap();
    assert_eq!(explicit_all.len(), TOOL_GROUPS.len());

    let subset = parse_enabled_tool_groups(Some("sheets, docs, sheets")).unwrap();
    assert_eq!(subset, vec!["docs", "sheets"]);

    let err = parse_enabled_tool_groups(Some("docs,unknown")).unwrap_err();
    assert!(err.to_string().contains("Unknown MCP_TOOL_GROUPS"));
}

#[test]
fn registers_all_upstream_tools_with_valid_schemas() {
    let groups = parse_enabled_tool_groups(Some("all")).unwrap();
    let mut registry = ToolRegistry::new();
    register_all_tools(&mut registry, &groups);
    registry.build_cache();

    // Upstream defines 132 registrations across 7 groups, with `appendTableRows`
    // defined in both `docs` and `sheets`, giving 131 unique tool names.
    assert_eq!(registry.len(), 131);

    let expected_sample = [
        // Docs
        "readDocument",
        "listTabs",
        "renameTab",
        "addTab",
        "appendText",
        "insertText",
        "deleteRange",
        "modifyText",
        "findAndReplace",
        "findElement",
        "listSuggestions",
        "manageSuggestions",
        "insertTable",
        "insertTableWithData",
        "insertPageBreak",
        "insertSectionBreak",
        "updateSectionStyle",
        "insertImage",
        "insertDateChip",
        "insertPerson",
        "insertRichLink",
        "listSmartChips",
        "cloneTable",
        "listDocumentTables",
        "getTableStructure",
        "findSectionsByHeading",
        "replaceTableRowData",
        "deleteTableRows",
        "applyTextStyle",
        "batchApplyTextStyle",
        "applyParagraphStyle",
        "updateTableBorders",
        "updateTableCellStyle",
        "updateTableColumnWidth",
        "updateTableRowStyle",
        "listComments",
        "getComment",
        "addComment",
        "replyToComment",
        "resolveComment",
        "deleteComment",
        // Utils
        "replaceDocumentWithMarkdown",
        "appendMarkdown",
        "replaceRangeWithMarkdown",
        // Drive
        "listDocuments",
        "searchDocuments",
        "listDriveFiles",
        "searchDriveFiles",
        "getDocumentInfo",
        "createFolder",
        "listFolderContents",
        "getFolderInfo",
        "moveFile",
        "copyFile",
        "renameFile",
        "deleteFile",
        "createDocument",
        "createMarkdownFile",
        "readMarkdownFile",
        "updateMarkdownFile",
        "createDocumentFromTemplate",
        "downloadFile",
        "setFilePermission",
        // Sheets
        "readSpreadsheet",
        "writeSpreadsheet",
        "batchWrite",
        "appendRows",
        "clearRange",
        "getSpreadsheetInfo",
        "addSheet",
        "createSpreadsheet",
        "listSpreadsheets",
        "deleteSheet",
        "renameSheet",
        "duplicateSheet",
        "copySheetTo",
        "insertRows",
        "deleteRows",
        "formatCells",
        "readCellFormat",
        "copyFormatting",
        "freezeRowsAndColumns",
        "setColumnWidths",
        "autoResizeColumns",
        "autoResizeRows",
        "setRowHeights",
        "setCellBorders",
        "protectRange",
        "getConditionalFormatting",
        "deleteConditionalFormatting",
        "setDropdownValidation",
        "addConditionalFormatting",
        "groupRows",
        "ungroupAllRows",
        "createSheetsCellNote",
        "createSheetsComment",
        "listSheetsComments",
        "getSheetsComment",
        "replyToSheetsComment",
        "resolveSheetsComment",
        "deleteSheetsComment",
        "createTable",
        "listTables",
        "getTable",
        "deleteTable",
        "updateTableRange",
        "appendTableRows",
        "insertChart",
        "deleteChart",
        // Gmail
        "listMessages",
        "getMessage",
        "downloadMessageAttachment",
        "sendEmail",
        "trashMessage",
        "modifyMessageLabels",
        "listLabels",
        "createDraft",
        "listDrafts",
        "getDraft",
        "updateDraft",
        "sendDraft",
        "deleteDraft",
        "triageInbox",
        // Calendar
        "listEvents",
        "createEvent",
        "updateEvent",
        "deleteEvent",
        "quickAddEvent",
        // Script
        "createAppsScriptProject",
        "getAppsScriptContent",
        "updateAppsScriptContent",
    ];
    assert_eq!(expected_sample.len(), 131);

    let names: HashSet<&str> = registry.tool_names().into_iter().collect();
    for expected in expected_sample {
        assert!(
            names.contains(expected),
            "Missing expected MCP tool: {expected}"
        );
    }

    // Verify every tool has a valid JSON Schema object in cached tools/list
    let payload = registry.tools_list_payload();
    let list = payload["tools"].as_array().unwrap();
    assert_eq!(list.len(), 131);
    for tool in list {
        assert!(tool["name"].as_str().is_some_and(|s| !s.is_empty()));
        assert!(tool["description"].as_str().is_some_and(|s| !s.is_empty()));
        assert_eq!(tool["inputSchema"]["type"], "object");
    }
}

#[test]
fn group_filtering_isolates_docs_and_sheets() {
    let mut docs_only = ToolRegistry::new();
    register_all_tools(&mut docs_only, &["docs".to_string()]);
    assert!(docs_only.get("readDocument").is_some());
    assert!(docs_only.get("appendTableRows").is_some());
    assert!(docs_only.get("readSpreadsheet").is_none());
    assert!(docs_only.get("sendEmail").is_none());

    let mut sheets_only = ToolRegistry::new();
    register_all_tools(&mut sheets_only, &["sheets".to_string()]);
    assert!(sheets_only.get("readSpreadsheet").is_some());
    assert!(sheets_only.get("appendTableRows").is_some());
    assert!(sheets_only.get("readDocument").is_none());
}

#[tokio::test]
async fn mcp_handshake_and_mocked_google_api_calls() {
    // Spin up a local mock Google API server
    let mock_app = Router::new()
        .route(
            "/v1/documents/{doc_id}",
            get(|| async {
                Json(json!({
                    "documentId": "doc-123",
                    "title": "Test Doc",
                    "body": {
                        "content": [
                            {
                                "startIndex": 1,
                                "endIndex": 14,
                                "paragraph": {
                                    "paragraphStyle": { "namedStyleType": "HEADING_1" },
                                    "elements": [{
                                        "startIndex": 1,
                                        "endIndex": 14,
                                        "textRun": { "content": "Hello, Rust!\n" }
                                    }]
                                }
                            }
                        ]
                    }
                }))
            }),
        )
        .route(
            "/v1/documents/doc-123:batchUpdate",
            post(|| async {
                Json(json!({
                    "documentId": "doc-123",
                    "replies": [{}],
                    "commentUpdateState": "ALL_SAVED",
                    "suggestionResponses": [{ "createdSuggestionIds": ["suggest.abc"] }]
                }))
            }),
        )
        .route(
            "/v4/spreadsheets/{sheet_id}/values/{range}",
            get(|| async {
                Json(json!({
                    "range": "Sheet1!A1:B2",
                    "values": [["Name", "Lang"], ["gdoc-mcp", "Rust"]]
                }))
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, mock_app).await;
    });

    let base = format!("http://{addr}");
    let endpoints = GoogleEndpoints {
        docs: base.clone(),
        drive: base.clone(),
        sheets: base.clone(),
        gmail: base.clone(),
        calendar: base.clone(),
        script: base,
    };

    let google = GoogleClients::new(
        reqwest::Client::new(),
        Arc::new(AuthProvider::Static(StaticTokenProvider::new("test-token"))),
    )
    .with_endpoints(endpoints);

    let ctx = ToolContext {
        google,
        is_remote: false,
        base_url: None,
        download_proxy: Arc::new(DownloadProxy::new()),
    };

    let mut registry = ToolRegistry::new();
    register_all_tools(
        &mut registry,
        &parse_enabled_tool_groups(Some("all")).unwrap(),
    );
    registry.build_cache();

    // 1. initialize
    let init_resp = handle_rpc_request(
        &registry,
        Some(ctx.clone()),
        JsonRpcRequest {
            jsonrpc: Some("2.0".into()),
            id: Some(json!(1)),
            method: "initialize".into(),
            params: json!({ "protocolVersion": "2024-11-05" }),
        },
    )
    .await
    .unwrap();
    assert!(init_resp.error.is_none());
    assert_eq!(init_resp.result.unwrap()["protocolVersion"], "2024-11-05");

    // 2. readDocument (markdown format)
    let read_resp = handle_rpc_request(
        &registry,
        Some(ctx.clone()),
        JsonRpcRequest {
            jsonrpc: Some("2.0".into()),
            id: Some(json!(2)),
            method: "tools/call".into(),
            params: json!({
                "name": "readDocument",
                "arguments": { "documentId": "doc-123", "format": "markdown" }
            }),
        },
    )
    .await
    .unwrap();
    let read_text = read_resp.result.unwrap()["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(read_text, "# Hello, Rust!");

    // 3. appendText with suggestMode=true
    let suggest_resp = handle_rpc_request(
        &registry,
        Some(ctx.clone()),
        JsonRpcRequest {
            jsonrpc: Some("2.0".into()),
            id: Some(json!(3)),
            method: "tools/call".into(),
            params: json!({
                "name": "appendText",
                "arguments": {
                    "documentId": "doc-123",
                    "text": "Suggested line",
                    "suggestMode": true
                }
            }),
        },
    )
    .await
    .unwrap();
    let suggest_text = suggest_resp.result.unwrap()["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(suggest_text.contains("ALL_SAVED"));
    assert!(suggest_text.contains("created: 1"));

    // 4. readSpreadsheet
    let sheet_resp = handle_rpc_request(
        &registry,
        Some(ctx),
        JsonRpcRequest {
            jsonrpc: Some("2.0".into()),
            id: Some(json!(4)),
            method: "tools/call".into(),
            params: json!({
                "name": "readSpreadsheet",
                "arguments": {
                    "spreadsheetId": "sheet-1",
                    "range": "Sheet1!A1:B2"
                }
            }),
        },
    )
    .await
    .unwrap();
    let sheet_text = sheet_resp.result.unwrap()["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(sheet_text.contains("gdoc-mcp"));
    assert!(sheet_text.contains("Rust"));
}

#[tokio::test]
async fn remote_http_routes_and_oauth_metadata() {
    let mut registry = ToolRegistry::new();
    register_all_tools(
        &mut registry,
        &parse_enabled_tool_groups(Some("all")).unwrap(),
    );
    registry.build_cache();

    let http = reqwest::Client::new();
    let oauth_proxy = Arc::new(OAuthProxy::new(
        http.clone(),
        "https://mcp.example.com".to_string(),
        ClientSecrets {
            client_id: "cid".to_string(),
            client_secret: "csec".to_string(),
        },
        Some("test-secret-key".to_string()),
    ));

    let state = Arc::new(HttpServerState {
        registry: Arc::new(registry),
        http,
        oauth_proxy,
        download_proxy: Arc::new(DownloadProxy::new()),
        allowed_domains: vec![],
        stateless: true,
        sessions: Mutex::new(HashSet::new()),
    });

    let app = build_remote_router(state);

    // Landing page
    let res = app
        .clone()
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);

    // OAuth well-known metadata
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/.well-known/oauth-authorization-server")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);

    // Unauthenticated /mcp returns 401 with WWW-Authenticate
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    assert!(res.headers().contains_key("www-authenticate"));

    // Invalid download token returns 410 Gone
    let res = app
        .oneshot(
            Request::builder()
                .uri("/download/nonexistent-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::GONE);
}

/// Serves `response` verbatim to every connection, then closes it.
async fn raw_http_server(response: &'static str) -> GoogleEndpoints {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = [0u8; 8192];
            let _ = sock.read(&mut buf).await;
            let _ = sock.write_all(response.as_bytes()).await;
        }
    });
    GoogleEndpoints {
        docs: base.clone(),
        drive: base.clone(),
        sheets: base.clone(),
        gmail: base.clone(),
        calendar: base.clone(),
        script: base,
    }
}

async fn call_tool(
    endpoints: GoogleEndpoints,
    name: &str,
    args: serde_json::Value,
) -> serde_json::Value {
    let mut registry = ToolRegistry::new();
    register_all_tools(
        &mut registry,
        &parse_enabled_tool_groups(Some("all")).unwrap(),
    );
    let ctx = ToolContext {
        google: GoogleClients::new(
            reqwest::Client::new(),
            Arc::new(AuthProvider::Static(StaticTokenProvider::new("test-token"))),
        )
        .with_endpoints(endpoints),
        is_remote: false,
        base_url: None,
        download_proxy: Arc::new(DownloadProxy::new()),
    };
    handle_rpc_request(
        &registry,
        Some(ctx),
        JsonRpcRequest {
            jsonrpc: Some("2.0".into()),
            id: Some(json!(1)),
            method: "tools/call".into(),
            params: json!({ "name": name, "arguments": args }),
        },
    )
    .await
    .unwrap()
    .result
    .unwrap()
}

#[tokio::test]
async fn interrupted_responses_are_errors_not_empty_results() {
    const TRUNCATED: &str =
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 500\r\n\r\n{\"files\":[";
    for (tool, args, may_have_applied) in [
        ("listDocuments", json!({}), false),
        (
            "readSpreadsheet",
            json!({ "spreadsheetId": "s", "range": "A1:B2" }),
            false,
        ),
        (
            "sendEmail",
            json!({ "to": "a@example.com", "subject": "s", "body": "b" }),
            true,
        ),
        (
            "createMarkdownFile",
            json!({ "title": "t", "content": "c" }),
            true,
        ),
        (
            "updateMarkdownFile",
            json!({ "fileId": "f", "content": "c" }),
            false,
        ),
    ] {
        let result = call_tool(raw_http_server(TRUNCATED).await, tool, args).await;
        let text = result["content"][0]["text"].as_str().unwrap();
        assert_eq!(result["isError"], true, "{tool}: {text}");
        assert!(text.contains("interrupted"), "{tool}: {text}");
        assert_eq!(text.contains("may have been applied"), may_have_applied, "{tool}: {text}");
    }
}

#[tokio::test]
async fn empty_body_is_an_error_for_reads_but_fine_for_deletes() {
    const EMPTY: &str = "HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
    let read = call_tool(raw_http_server(EMPTY).await, "listDocuments", json!({})).await;
    assert_eq!(read["isError"], true, "{read}");

    const NO_CONTENT: &str = "HTTP/1.1 204 No Content\r\nconnection: close\r\n\r\n";
    let deleted = call_tool(
        raw_http_server(NO_CONTENT).await,
        "deleteDraft",
        json!({ "draftId": "d" }),
    )
    .await;
    assert!(deleted.get("isError").is_none(), "{deleted}");
}
