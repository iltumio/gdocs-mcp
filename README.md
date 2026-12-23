# gdoc-mcp (Pure Rust)

A pure Rust rewrite of [a-bonus/google-docs-mcp](https://github.com/a-bonus/google-docs-mcp) — a Model Context Protocol (MCP) server for **Google Docs, Google Sheets, Google Drive, Gmail, Google Calendar, and Google Apps Script**.

Built on `reqwest` + `rustls`, `axum`, `tokio`, `aes-gcm`, `rsa` and `pulldown-cmark`; no OpenSSL.

## Features

- **Full tool parity (130+ MCP tools)** across 7 configurable tool groups (`MCP_TOOL_GROUPS`):
  - `docs` — read/write/markdown/JSON, tabs, find & replace, findElement, suggestion mode (`suggestMode`, `listSuggestions`, `manageSuggestions`), tables, smart chips (date/person/richLink), page/section breaks & landscape orientation, images, text/paragraph/table formatting, comments
  - `utils` — `replaceDocumentWithMarkdown`, `appendMarkdown`, `replaceRangeWithMarkdown` (bidirectional Markdown <-> Google Docs with UTF-16 index accuracy)
  - `drive` — list/search Docs & Drive files, folders, copy/move/rename/delete, templates, native `.md` files, secure `downloadFile` (local path-guard & remote encrypted download proxy), permissions
  - `sheets` — read/write/batchWrite/append/clear, sheet management, cell formatting, borders, column/row sizing, freeze, grouping, range protection, dropdown validation, conditional formatting, tables, charts, cell notes & anchored comments
  - `gmail` — list/get/send/trash messages, label management, drafts CRUD & send, inbox triage, secure attachment downloads
  - `calendar` — list/create/update/delete/quickAdd events (with Google Meet support)
  - `script` — create/get/update Google Apps Script projects
- **Dual transport**:
  - **stdio** (default): fast startup, cached `tools/list`, lazy auth warmup (never blocks `initialize`), Linux orphan-process watchdog
  - **Streamable HTTP (`MCP_TRANSPORT=httpStream`)**: `/mcp` endpoint with optional stateless mode (`MCP_STATELESS=true`), built-in MCP OAuth 2.1 proxy with Google offline access (`access_type=offline&prompt=consent`), `ALLOWED_DOMAINS` Google Workspace domain enforcement, bilingual landing page (`GET /`), and AES-256-GCM encrypted one-time download proxy (`GET /download/:token`)
- **Multiple auth modes**:
  - Interactive OAuth 2.0 browser flow (`gdoc-mcp auth`) storing refresh tokens in `$XDG_CONFIG_HOME/google-docs-mcp[/<GOOGLE_MCP_PROFILE>]/token.json` (`0600`)
  - Service Account RS256 JWT authentication (`SERVICE_ACCOUNT_PATH`, optional `GOOGLE_IMPERSONATE_USER`)
  - Remote multi-user OAuth 2.1 proxy (`BASE_URL`, `GOOGLE_CLIENT_ID`, `GOOGLE_CLIENT_SECRET`)

## Build

```bash
cargo build --release
```

Binary output: `target/release/gdoc-mcp`.

## Usage

### 1. Authenticate (local stdio mode)

Provide OAuth credentials via `GOOGLE_CLIENT_ID` + `GOOGLE_CLIENT_SECRET` environment variables or a `credentials.json` file (Desktop app / Web application OAuth client from Google Cloud Console), then run:

```bash
./target/release/gdoc-mcp auth
```

### 2. Run as stdio MCP server

```bash
./target/release/gdoc-mcp
```

Optional environment variables:
- `MCP_TOOL_GROUPS=docs,drive,sheets` — enable only specific tool groups (`docs`, `drive`, `sheets`, `utils`, `gmail`, `calendar`, `script`, or `all`)
- `GOOGLE_MCP_PROFILE=work` — isolate OAuth tokens per account profile
- `SERVICE_ACCOUNT_PATH=/path/to/sa.json` + `GOOGLE_IMPERSONATE_USER=user@domain.com` — service account auth
- `GOOGLE_DOCS_MCP_DOWNLOAD_ROOTS=/path/to/dir` — allowed roots for `downloadFile` / `downloadMessageAttachment`
- `GMAIL_ATTACHMENT_ROOTS=/path/to/dir` — directories email attachments may be read from (attachments are refused while unset)

### 3. Run as remote Streamable HTTP server

```bash
MCP_TRANSPORT=httpStream \
BASE_URL=https://mcp.example.com \
GOOGLE_CLIENT_ID=... \
GOOGLE_CLIENT_SECRET=... \
PORT=8080 \
./target/release/gdoc-mcp
```

Optional:
- `MCP_STATELESS=true` — disable in-memory session tracking for serverless deployments
- `ALLOWED_DOMAINS=example.com` — restrict access by Google Workspace `hd` claim
- `TOKEN_ENCRYPTION_KEY=...` — stable AES-256-GCM key for swapped OAuth tokens and client registrations. With it, users stay signed in across restarts
- `TOKEN_STORE_PATH=/data/tokens.json` — file for the encrypted tokens (default: `remote-tokens.json` in the config directory). Put it on a persistent volume, and do not share it between server instances

## Testing

```bash
cargo test
```
