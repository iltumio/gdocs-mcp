use axum::http::HeaderMap;
use axum::response::Html;

struct LandingTexts {
    title: &'static str,
    subtitle: &'static str,
    setup: &'static str,
    step1: &'static str,
    step2: &'static str,
    step3: &'static str,
    step4: &'static str,
    config: &'static str,
    copy: &'static str,
    copied: &'static str,
    tools: &'static str,
    footer: &'static str,
}

const EN_TEXTS: LandingTexts = LandingTexts {
    title: "Google Docs MCP Server",
    subtitle: "Model Context Protocol server for Google Docs, Sheets, Drive, Gmail &amp; Calendar",
    setup: "Setup",
    step1: "Copy the configuration below",
    step2: "Open <strong>Cursor Settings → Tools &amp; MCP → Add new MCP server</strong>",
    step3: "Paste the JSON and save",
    step4: "Cursor will prompt you to sign in with Google on first use",
    config: "Cursor MCP Configuration",
    copy: "Copy",
    copied: "Copied!",
    tools: "tools available",
    footer: "Powered by <a href=\"https://github.com/a-bonus/google-docs-mcp\">a-bonus/google-docs-mcp</a> (Rust)",
};

const CS_TEXTS: LandingTexts = LandingTexts {
    title: "Google Docs MCP Server",
    subtitle: "Model Context Protocol server pro Google Docs, Sheets, Drive, Gmail &amp; Calendar",
    setup: "Nastavení",
    step1: "Zkopírujte konfiguraci níže",
    step2: "Otevřete <strong>Cursor Settings → Tools &amp; MCP → Add new MCP server</strong>",
    step3: "Vložte JSON a uložte",
    step4: "Cursor vás při prvním použití vyzve k přihlášení přes Google",
    config: "Konfigurace pro Cursor",
    copy: "Kopírovat",
    copied: "Zkopírováno!",
    tools: "dostupných nástrojů",
    footer: "Poháněno <a href=\"https://github.com/a-bonus/google-docs-mcp\">a-bonus/google-docs-mcp</a> (Rust)",
};

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub fn render_landing_page(headers: &HeaderMap, base_url: &str, tool_count: usize) -> Html<String> {
    let accept_lang = headers
        .get("accept-language")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let (lang, t) = if accept_lang.to_ascii_lowercase().starts_with("cs") {
        ("cs", &CS_TEXTS)
    } else {
        ("en", &EN_TEXTS)
    };

    let mcp_url = format!("{}/mcp", base_url.trim_end_matches('/'));
    let config_json = serde_json::to_string_pretty(&serde_json::json!({
        "mcpServers": {
            "google-docs": {
                "type": "streamableHttp",
                "url": mcp_url
            }
        }
    }))
    .unwrap_or_default();

    let js_cfg = serde_json::to_string(&config_json)
        .unwrap_or_else(|_| "\"\"".to_string())
        .replace('<', "\\u003c");

    let html = format!(
        r#"<!DOCTYPE html>
<html lang="{lang}">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>{title}</title>
  <style>
    *, *::before, *::after {{ box-sizing: border-box; margin: 0; padding: 0; }}
    body {{ font-family: system-ui, -apple-system, sans-serif; background: #f8f9fa; color: #1a1a1a; line-height: 1.6; padding: 2rem 1rem; }}
    .container {{ max-width: 640px; margin: 0 auto; }}
    h1 {{ font-size: 1.75rem; font-weight: 700; margin-bottom: 0.25rem; }}
    .subtitle {{ color: #666; margin-bottom: 2rem; }}
    .badge {{ display: inline-block; background: #e8f5e9; color: #2e7d32; font-size: 0.8rem; font-weight: 600; padding: 0.2rem 0.6rem; border-radius: 99px; margin-left: 0.5rem; vertical-align: middle; }}
    h2 {{ font-size: 1.1rem; font-weight: 600; margin: 1.5rem 0 0.75rem; }}
    ol {{ padding-left: 1.5rem; margin-bottom: 1.5rem; }}
    li {{ margin-bottom: 0.4rem; }}
    .code-block {{ position: relative; background: #1e1e1e; color: #d4d4d4; border-radius: 8px; padding: 1rem; font-family: 'SF Mono', 'Fira Code', monospace; font-size: 0.85rem; overflow-x: auto; white-space: pre; margin-bottom: 1.5rem; }}
    .copy-btn {{ position: absolute; top: 0.5rem; right: 0.5rem; background: #333; color: #ccc; border: none; border-radius: 4px; padding: 0.3rem 0.6rem; font-size: 0.75rem; cursor: pointer; transition: background 0.2s; }}
    .copy-btn:hover {{ background: #555; }}
    .footer {{ margin-top: 2rem; padding-top: 1rem; border-top: 1px solid #ddd; color: #888; font-size: 0.8rem; }}
    .footer a {{ color: #666; }}
  </style>
</head>
<body>
  <div class="container">
    <h1>{title} <span class="badge">{tool_count} {tools}</span></h1>
    <p class="subtitle">{subtitle}</p>
    <h2>{setup}</h2>
    <ol>
      <li>{step1}</li>
      <li>{step2}</li>
      <li>{step3}</li>
      <li>{step4}</li>
    </ol>
    <h2>{config}</h2>
    <div class="code-block"><button class="copy-btn" onclick="copyConfig()">{copy}</button><code id="config">{escaped_cfg}</code></div>
    <p class="footer">{footer}</p>
  </div>
  <script>
    var _cfg = {js_cfg};
    function copyConfig() {{
      navigator.clipboard.writeText(_cfg);
      var btn = document.querySelector('.copy-btn');
      btn.textContent = '{copied}';
      setTimeout(function() {{ btn.textContent = '{copy}'; }}, 2000);
    }}
  </script>
</body>
</html>"#,
        lang = lang,
        title = t.title,
        tool_count = tool_count,
        tools = t.tools,
        subtitle = t.subtitle,
        setup = t.setup,
        step1 = t.step1,
        step2 = t.step2,
        step3 = t.step3,
        step4 = t.step4,
        config = t.config,
        copy = t.copy,
        copied = t.copied,
        escaped_cfg = escape_html(&config_json),
        footer = t.footer,
        js_cfg = js_cfg,
    );

    Html(html)
}
