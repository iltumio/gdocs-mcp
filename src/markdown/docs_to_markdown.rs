use serde_json::Value;

const CODE_FONT_FAMILIES: &[&str] = &["Roboto Mono", "Courier New", "Consolas", "monospace"];

/// Converts Google Docs JSON structure (`{ body, lists }`) to a markdown string.
pub fn docs_json_to_markdown(doc_data: &Value) -> String {
    let Some(content) = doc_data
        .get("body")
        .and_then(|b| b.get("content"))
        .and_then(|c| c.as_array())
    else {
        return String::new();
    };

    let empty_lists = serde_json::Map::new();
    let lists = doc_data
        .get("lists")
        .and_then(|l| l.as_object())
        .unwrap_or(&empty_lists);

    let mut markdown = String::new();

    for element in content {
        if let Some(para) = element.get("paragraph") {
            markdown.push_str(&convert_paragraph(para, lists));
        } else if let Some(table) = element.get("table") {
            markdown.push_str(&convert_table(table));
        } else if element.get("sectionBreak").is_some() {
            markdown.push_str("\n---\n\n");
        }
    }

    markdown.trim().to_string()
}

fn convert_paragraph(paragraph: &Value, lists: &serde_json::Map<String, Value>) -> String {
    let heading_level = get_heading_level(paragraph);
    let list_info = get_list_info(paragraph, lists);

    let elements = paragraph
        .get("elements")
        .and_then(|e| e.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let text = extract_formatted_text(elements);
    let trimmed = text.trim();

    if let Some(level) = heading_level
        && !trimmed.is_empty()
    {
        let hashes = "#".repeat(level.min(6));
        return format!("{hashes} {trimmed}\n\n");
    }

    if let Some((ordered, nesting)) = list_info
        && !trimmed.is_empty()
    {
        let indent = "  ".repeat(nesting);
        let marker = if ordered { "1." } else { "-" };
        return format!("{indent}{marker} {trimmed}\n");
    }

    if !trimmed.is_empty() {
        return format!("{trimmed}\n\n");
    }

    "\n".to_string()
}

fn get_heading_level(paragraph: &Value) -> Option<usize> {
    let style_type = paragraph
        .get("paragraphStyle")
        .and_then(|ps| ps.get("namedStyleType"))
        .and_then(|v| v.as_str())?;

    if style_type == "TITLE" {
        return Some(1);
    }
    if style_type == "SUBTITLE" {
        return Some(2);
    }
    if let Some(rest) = style_type.strip_prefix("HEADING_")
        && rest.len() == 1
        && let Ok(n) = rest.parse::<usize>()
    {
        return Some(n);
    }
    None
}

fn get_list_info(
    paragraph: &Value,
    lists: &serde_json::Map<String, Value>,
) -> Option<(bool, usize)> {
    let bullet = paragraph.get("bullet")?;
    let nesting_level = bullet
        .get("nestingLevel")
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as usize;
    let list_id = bullet.get("listId").and_then(|v| v.as_str());
    let mut ordered = false;

    if let Some(lid) = list_id
        && let Some(levels) = lists
            .get(lid)
            .and_then(|l| l.get("listProperties"))
            .and_then(|lp| lp.get("nestingLevels"))
            .and_then(|nl| nl.as_array())
        && let Some(level) = levels.get(nesting_level)
        && let Some(glyph_type) = level.get("glyphType").and_then(|v| v.as_str())
        && !glyph_type.is_empty()
        && glyph_type != "GLYPH_TYPE_UNSPECIFIED"
    {
        ordered = true;
    }

    Some((ordered, nesting_level))
}

fn extract_formatted_text(elements: &[Value]) -> String {
    let mut result = String::new();
    for el in elements {
        if let Some(tr) = el.get("textRun") {
            result.push_str(&convert_text_run(tr));
        }
    }
    result
}

fn is_code_styled(style: &Value) -> bool {
    style
        .get("weightedFontFamily")
        .and_then(|w| w.get("fontFamily"))
        .and_then(|v| v.as_str())
        .is_some_and(|ff| CODE_FONT_FAMILIES.contains(&ff))
}

fn convert_text_run(text_run: &Value) -> String {
    let text = text_run
        .get("content")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let Some(style) = text_run.get("textStyle") else {
        return text.to_string();
    };

    if is_code_styled(style) {
        let trimmed = text.strip_suffix('\n').unwrap_or(text);
        if !trimmed.is_empty() {
            return format!(
                "`{trimmed}`{}",
                if text.ends_with('\n') { "\n" } else { "" }
            );
        }
        return text.to_string();
    }

    let trailing_newline = text.ends_with('\n');
    let content = if trailing_newline {
        &text[..text.len() - 1]
    } else {
        text
    };
    if content.is_empty() {
        return text.to_string();
    }

    let bold = style.get("bold").and_then(|v| v.as_bool()).unwrap_or(false);
    let italic = style
        .get("italic")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let strikethrough = style
        .get("strikethrough")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let underline = style
        .get("underline")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let link_url = style
        .get("link")
        .and_then(|l| l.get("url"))
        .and_then(|v| v.as_str());

    let mut formatted = content.to_string();
    if bold && italic {
        formatted = format!("***{formatted}***");
    } else if bold {
        formatted = format!("**{formatted}**");
    } else if italic {
        formatted = format!("*{formatted}*");
    }

    if strikethrough {
        formatted = format!("~~{formatted}~~");
    }

    if underline && link_url.is_none() {
        formatted = format!("<u>{formatted}</u>");
    }

    if let Some(url) = link_url {
        formatted = format!("[{formatted}]({url})");
    }

    if trailing_newline {
        formatted.push('\n');
    }
    formatted
}

fn convert_table(table: &Value) -> String {
    let Some(rows) = table.get("tableRows").and_then(|v| v.as_array()) else {
        return String::new();
    };
    if rows.is_empty() {
        return String::new();
    }

    if is_code_block_table(table) {
        return convert_code_block_table(table);
    }

    let mut markdown = String::from("\n");
    let mut is_first_row = true;

    for row in rows {
        let Some(cells) = row.get("tableCells").and_then(|v| v.as_array()) else {
            continue;
        };
        markdown.push('|');
        for cell in cells {
            let cell_text = extract_cell_text(cell);
            markdown.push_str(&format!(" {cell_text} |"));
        }
        markdown.push('\n');

        if is_first_row {
            markdown.push('|');
            for _ in 0..cells.len() {
                markdown.push_str(" --- |");
            }
            markdown.push('\n');
            is_first_row = false;
        }
    }

    markdown.push('\n');
    markdown
}

fn is_code_block_table(table: &Value) -> bool {
    let Some(rows) = table.get("tableRows").and_then(|v| v.as_array()) else {
        return false;
    };
    if rows.len() != 1 {
        return false;
    }
    let Some(cells) = rows[0].get("tableCells").and_then(|v| v.as_array()) else {
        return false;
    };
    if cells.len() != 1 {
        return false;
    }

    let cell = &cells[0];
    if let Some(bg) = cell
        .get("tableCellStyle")
        .and_then(|s| s.get("backgroundColor"))
        .and_then(|b| b.get("color"))
        .and_then(|c| c.get("rgbColor"))
    {
        let r = bg.get("red").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let g = bg.get("green").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let b = bg.get("blue").and_then(|v| v.as_f64()).unwrap_or(0.0);
        if r > 0.85 && g > 0.85 && b > 0.85 && r < 1.0 && g < 1.0 && b < 1.0 {
            return true;
        }
    }

    if let Some(content) = cell.get("content").and_then(|v| v.as_array()) {
        for el in content {
            if let Some(pes) = el
                .get("paragraph")
                .and_then(|p| p.get("elements"))
                .and_then(|e| e.as_array())
            {
                for pe in pes {
                    if let Some(ts) = pe.get("textRun").and_then(|tr| tr.get("textStyle"))
                        && is_code_styled(ts)
                    {
                        return true;
                    }
                }
            }
        }
    }

    false
}

fn convert_code_block_table(table: &Value) -> String {
    let cell = &table["tableRows"][0]["tableCells"][0];
    let mut code_text = String::new();
    if let Some(content) = cell.get("content").and_then(|v| v.as_array()) {
        for el in content {
            if let Some(pes) = el
                .get("paragraph")
                .and_then(|p| p.get("elements"))
                .and_then(|e| e.as_array())
            {
                for pe in pes {
                    if let Some(c) = pe
                        .get("textRun")
                        .and_then(|tr| tr.get("content"))
                        .and_then(|v| v.as_str())
                    {
                        code_text.push_str(c);
                    }
                }
            }
        }
    }
    if code_text.ends_with('\n') {
        code_text.pop();
    }
    format!("\n```\n{code_text}\n```\n\n")
}

fn extract_cell_text(cell: &Value) -> String {
    let mut text = String::new();
    if let Some(content) = cell.get("content").and_then(|v| v.as_array()) {
        for el in content {
            if let Some(pes) = el
                .get("paragraph")
                .and_then(|p| p.get("elements"))
                .and_then(|e| e.as_array())
            {
                for pe in pes {
                    if let Some(c) = pe
                        .get("textRun")
                        .and_then(|tr| tr.get("content"))
                        .and_then(|v| v.as_str())
                    {
                        text.push_str(c.replace('\n', " ").trim());
                    }
                }
            }
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn converts_heading_bold_and_code() {
        let doc = json!({
            "body": {
                "content": [
                    {
                        "paragraph": {
                            "paragraphStyle": { "namedStyleType": "HEADING_1" },
                            "elements": [{ "textRun": { "content": "Hello World\n" } }]
                        }
                    },
                    {
                        "paragraph": {
                            "elements": [
                                { "textRun": { "content": "This is " } },
                                { "textRun": { "content": "bold", "textStyle": { "bold": true } } },
                                { "textRun": { "content": " and " } },
                                { "textRun": { "content": "code", "textStyle": { "weightedFontFamily": { "fontFamily": "Roboto Mono" } } } },
                                { "textRun": { "content": "\n" } }
                            ]
                        }
                    }
                ]
            }
        });
        let md = docs_json_to_markdown(&doc);
        assert_eq!(md, "# Hello World\n\nThis is **bold** and `code`");
    }
}
