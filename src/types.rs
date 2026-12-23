use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::OnceLock;

use crate::error::{ToolError, ToolResult};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RgbColor {
    pub red: f64,
    pub green: f64,
    pub blue: f64,
}

fn hex_regex() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"^#?([0-9A-Fa-f]{3}|[0-9A-Fa-f]{6})$").unwrap())
}

pub fn validate_hex_color(color: &str) -> bool {
    hex_regex().is_match(color)
}

pub fn hex_to_rgb_color(hex: &str) -> Option<RgbColor> {
    if hex.is_empty() {
        return None;
    }
    let clean = hex.strip_prefix('#').unwrap_or(hex);
    let expanded = if clean.len() == 3 {
        let mut s = String::with_capacity(6);
        for ch in clean.chars() {
            s.push(ch);
            s.push(ch);
        }
        s
    } else if clean.len() == 6 {
        clean.to_string()
    } else {
        return None;
    };

    let bigint = u32::from_str_radix(&expanded, 16).ok()?;
    let r = ((bigint >> 16) & 255) as f64 / 255.0;
    let g = ((bigint >> 8) & 255) as f64 / 255.0;
    let b = (bigint & 255) as f64 / 255.0;
    Some(RgbColor {
        red: r,
        green: g,
        blue: b,
    })
}

pub fn validate_http_url(url: &str) -> ToolResult<()> {
    let parsed =
        url::Url::parse(url).map_err(|_| ToolError::user(format!("Invalid URL: {url}")))?;
    match parsed.scheme().to_ascii_lowercase().as_str() {
        "http" | "https" => Ok(()),
        _ => Err(ToolError::user("Only http/https URLs are allowed.")),
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextStyleArgs {
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub underline: Option<bool>,
    pub strikethrough: Option<bool>,
    pub font_size: Option<f64>,
    pub font_family: Option<String>,
    pub foreground_color: Option<String>,
    pub background_color: Option<String>,
    pub link_url: Option<String>,
}

impl TextStyleArgs {
    pub fn has_any(&self) -> bool {
        self.bold.is_some()
            || self.italic.is_some()
            || self.underline.is_some()
            || self.strikethrough.is_some()
            || self.font_size.is_some()
            || self.font_family.is_some()
            || self.foreground_color.is_some()
            || self.background_color.is_some()
            || self.link_url.is_some()
    }

    pub fn validate(&self) -> ToolResult<()> {
        if !self.has_any() {
            return Err(ToolError::user(
                "At least one text style option must be provided.",
            ));
        }
        if let Some(size) = self.font_size
            && size < 1.0
        {
            return Err(ToolError::user("fontSize must be at least 1."));
        }
        if let Some(ref c) = self.foreground_color
            && !validate_hex_color(c)
        {
            return Err(ToolError::user(
                "Invalid hex color format for foregroundColor (e.g., #FF0000 or #F00)",
            ));
        }
        if let Some(ref c) = self.background_color
            && !validate_hex_color(c)
        {
            return Err(ToolError::user(
                "Invalid hex color format for backgroundColor (e.g., #00FF00 or #0F0)",
            ));
        }
        if let Some(ref u) = self.link_url {
            validate_http_url(u)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParagraphStyleArgs {
    pub alignment: Option<String>,
    pub indent_start: Option<f64>,
    pub indent_end: Option<f64>,
    pub space_above: Option<f64>,
    pub space_below: Option<f64>,
    pub named_style_type: Option<String>,
    pub keep_with_next: Option<bool>,
}

impl ParagraphStyleArgs {
    pub fn has_any(&self) -> bool {
        self.alignment.is_some()
            || self.indent_start.is_some()
            || self.indent_end.is_some()
            || self.space_above.is_some()
            || self.space_below.is_some()
            || self.named_style_type.is_some()
            || self.keep_with_next.is_some()
    }

    pub fn validate(&self) -> ToolResult<()> {
        if !self.has_any() {
            return Err(ToolError::user(
                "At least one paragraph style option must be provided.",
            ));
        }
        if let Some(ref align) = self.alignment
            && !matches!(align.as_str(), "START" | "END" | "CENTER" | "JUSTIFIED")
        {
            return Err(ToolError::user(format!("Invalid alignment: {align}")));
        }
        if let Some(ref ns) = self.named_style_type
            && !matches!(
                ns.as_str(),
                "NORMAL_TEXT"
                    | "TITLE"
                    | "SUBTITLE"
                    | "HEADING_1"
                    | "HEADING_2"
                    | "HEADING_3"
                    | "HEADING_4"
                    | "HEADING_5"
                    | "HEADING_6"
            )
        {
            return Err(ToolError::user(format!("Invalid namedStyleType: {ns}")));
        }
        Ok(())
    }
}

/// Helper JSON Schema builders matching upstream Zod schemas.
pub fn document_id_prop() -> Value {
    json!({
        "type": "string",
        "description": "The document ID — the long string between /d/ and /edit in a Google Docs URL."
    })
}

pub fn spreadsheet_id_prop() -> Value {
    json!({
        "type": "string",
        "description": "The spreadsheet ID — the long string between /d/ and /edit in a Google Sheets URL."
    })
}

pub fn range_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "startIndex": {
                "type": "integer",
                "minimum": 1,
                "description": "The starting index of the text range (inclusive, starts from 1)."
            },
            "endIndex": {
                "type": "integer",
                "minimum": 1,
                "description": "The ending index of the text range (exclusive)."
            }
        },
        "required": ["startIndex", "endIndex"]
    })
}

pub fn text_find_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "textToFind": {
                "type": "string",
                "minLength": 1,
                "description": "The exact text string to locate."
            },
            "matchInstance": {
                "type": "integer",
                "minimum": 1,
                "default": 1,
                "description": "Which instance of the text to target (1st, 2nd, etc.). Defaults to 1."
            }
        },
        "required": ["textToFind"],
        "additionalProperties": false
    })
}

pub fn text_style_schema() -> Value {
    json!({
        "type": "object",
        "description": "Parameters for character-level text formatting.",
        "properties": {
            "bold": { "type": "boolean", "description": "Apply bold formatting." },
            "italic": { "type": "boolean", "description": "Apply italic formatting." },
            "underline": { "type": "boolean", "description": "Apply underline formatting." },
            "strikethrough": { "type": "boolean", "description": "Apply strikethrough formatting." },
            "fontSize": { "type": "number", "minimum": 1, "description": "Set font size (in points, e.g., 12)." },
            "fontFamily": { "type": "string", "description": "Set font family (e.g., \"Arial\", \"Times New Roman\")." },
            "foregroundColor": { "type": "string", "description": "Set text color using hex format (e.g., \"#FF0000\")." },
            "backgroundColor": { "type": "string", "description": "Set text background color using hex format (e.g., \"#FFFF00\")." },
            "linkUrl": { "type": "string", "format": "uri", "description": "Make the text a hyperlink pointing to this URL (http or https only)." }
        }
    })
}

pub fn paragraph_style_schema() -> Value {
    json!({
        "type": "object",
        "description": "Parameters for paragraph-level formatting.",
        "properties": {
            "alignment": {
                "type": "string",
                "enum": ["START", "END", "CENTER", "JUSTIFIED"],
                "description": "Paragraph alignment. START=left for LTR languages, END=right for LTR languages."
            },
            "indentStart": { "type": "number", "minimum": 0, "description": "Left indentation in points." },
            "indentEnd": { "type": "number", "minimum": 0, "description": "Right indentation in points." },
            "spaceAbove": { "type": "number", "minimum": 0, "description": "Space before the paragraph in points." },
            "spaceBelow": { "type": "number", "minimum": 0, "description": "Space after the paragraph in points." },
            "namedStyleType": {
                "type": "string",
                "enum": [
                    "NORMAL_TEXT", "TITLE", "SUBTITLE",
                    "HEADING_1", "HEADING_2", "HEADING_3",
                    "HEADING_4", "HEADING_5", "HEADING_6"
                ],
                "description": "Apply a built-in named paragraph style (e.g., HEADING_1)."
            },
            "keepWithNext": {
                "type": "boolean",
                "description": "Keep this paragraph together with the next one on the same page."
            }
        }
    })
}

pub fn spreadsheet_cell_value_schema() -> Value {
    json!({
        "anyOf": [
            { "type": "string" },
            { "type": "number" },
            { "type": "boolean" },
            { "type": "null" }
        ]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_color_validation_and_conversion() {
        assert!(validate_hex_color("#FF0000"));
        assert!(validate_hex_color("0F0"));
        assert!(!validate_hex_color("#12345"));
        assert!(!validate_hex_color("GGGGGG"));

        let c = hex_to_rgb_color("#FF8000").unwrap();
        assert!((c.red - 1.0).abs() < 1e-6);
        assert!((c.green - 128.0 / 255.0).abs() < 1e-6);
        assert!((c.blue - 0.0).abs() < 1e-6);

        let short = hex_to_rgb_color("#0F0").unwrap();
        assert!((short.red - 0.0).abs() < 1e-6);
        assert!((short.green - 1.0).abs() < 1e-6);
        assert!((short.blue - 0.0).abs() < 1e-6);
    }
}
