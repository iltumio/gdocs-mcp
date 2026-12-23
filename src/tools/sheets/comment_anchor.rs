//! Shared helpers for resolving the cell location of a spreadsheet comment.
//!
//! A comment can carry its location in two ways:
//!  1. A real Drive `anchor` field (present on native/human-created comments).
//!  2. A click-through deep link in the comment body, of the form
//!     `#gid=<sheetId>&range=<A1>`, which is what `createSheetsComment` writes
//!     for API-created comments (the Drive API cannot natively anchor
//!     spreadsheet comments — see `comments.rs`).
//!
//! Location-based filtering must understand both, otherwise comments created by
//! this server are invisible to cell/row/range filters.

use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommentLocation {
    pub sheet_id: i64,
    pub row: i64,
    pub col: i64,
}

/// Resolves a comment's cell location, preferring a real Drive anchor and
/// falling back to the deep link embedded in the comment body. Returns `None`
/// when neither source yields a location.
pub fn extract_comment_location(
    anchor: Option<&str>,
    content: Option<&str>,
) -> Option<CommentLocation> {
    if let Some(a) = anchor
        && let Some(loc) = parse_sheets_anchor(a)
    {
        return Some(loc);
    }

    content.and_then(parse_deep_link)
}

/// Parses a Drive Sheets anchor JSON string into a cell location.
/// Anchor shape: `{ a: [{ sht: { sid, rng: { r, c } } }] }`.
pub fn parse_sheets_anchor(anchor_str: &str) -> Option<CommentLocation> {
    let parsed: Value = serde_json::from_str(anchor_str).ok()?;
    let actions = parsed.get("a")?.as_array()?;
    for action in actions {
        if let Some(sht) = action.get("sht") {
            let sid = sht.get("sid").and_then(|v| v.as_i64());
            let rng = sht.get("rng");
            if let (Some(sheet_id), Some(rng_obj)) = (sid, rng)
                && rng_obj.is_object()
            {
                let row = rng_obj.get("r").and_then(|v| v.as_i64()).unwrap_or(0);
                let col = rng_obj.get("c").and_then(|v| v.as_i64()).unwrap_or(0);
                return Some(CommentLocation { sheet_id, row, col });
            }
        }
    }
    None
}

/// Parses a Sheets click-through deep link of the form
/// `#gid=<sheetId>&range=<A1>` out of free text. When the range spans multiple
/// cells, the top-left cell is used (matching the single-cell filter logic).
fn parse_deep_link(content: &str) -> Option<CommentLocation> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"#gid=(\d+)&range=([^&\s)]+)").unwrap());
    let caps = re.captures(content)?;

    let sheet_id: i64 = caps[1].parse().ok()?;
    let decoded = decode_uri_component(&caps[2]);
    // Strip an optional "Sheet!" prefix, then take the top-left cell of any range.
    let a1_range = match decoded.rfind('!') {
        Some(idx) => &decoded[idx + 1..],
        None => decoded.as_str(),
    };
    let top_left = a1_range.split(':').next()?;

    let (row, col) = a1_to_row_col(top_left)?;
    Some(CommentLocation { sheet_id, row, col })
}

/// Converts an A1 cell reference (e.g. "B3") to zero-based `(row, col)` indices.
/// Returns `None` for malformed input.
pub fn a1_to_row_col(a1: &str) -> Option<(i64, i64)> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^([A-Za-z]+)(\d+)$").unwrap());
    let caps = re.captures(a1.trim())?;
    let col_str = caps[1].to_ascii_uppercase();
    let mut col: i64 = 0;
    for b in col_str.bytes() {
        col = col.saturating_mul(26).saturating_add((b - b'A' + 1) as i64);
    }
    let row: i64 = caps[2].parse().ok()?;
    if row < 1 {
        return None;
    }
    Some((row - 1, col - 1))
}

/// Converts zero-based `(row, col)` indices back to an A1 cell reference.
pub fn row_col_to_a1(row: i64, col: i64) -> String {
    let mut col_str = String::new();
    let mut c = col;
    loop {
        let ch = (b'A' + (c % 26) as u8) as char;
        col_str.insert(0, ch);
        c = (c / 26) - 1;
        if c < 0 {
            break;
        }
    }
    format!("{col_str}{}", row + 1)
}

/// Percent-decodes a URI component (matches JS `decodeURIComponent`, keeping `+` literal).
pub fn decode_uri_component(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_string())
}

/// Percent-encodes a URI component matching JavaScript's `encodeURIComponent`.
pub fn encode_uri_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            )
        {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_real_drive_anchor() {
        let anchor = r#"{"r":"head","a":[{"sht":{"sid":12345,"rng":{"r":2,"c":1}}}]}"#;
        let loc = extract_comment_location(Some(anchor), Some("no link here"));
        assert_eq!(
            loc,
            Some(CommentLocation {
                sheet_id: 12345,
                row: 2,
                col: 1,
            })
        );
    }

    #[test]
    fn falls_back_to_deep_link() {
        let content = "Review: Bob's score looks off\n\n→ Sheet1!B3: https://docs.google.com/spreadsheets/d/ABC/edit#gid=0&range=B3";
        let loc = extract_comment_location(None, Some(content));
        assert_eq!(
            loc,
            Some(CommentLocation {
                sheet_id: 0,
                row: 2,
                col: 1,
            })
        );
    }

    #[test]
    fn prefers_anchor_over_deep_link() {
        let anchor = r#"{"a":[{"sht":{"sid":99,"rng":{"r":5,"c":5}}}]}"#;
        let loc = extract_comment_location(Some(anchor), Some("text #gid=0&range=A1"));
        assert_eq!(
            loc,
            Some(CommentLocation {
                sheet_id: 99,
                row: 5,
                col: 5,
            })
        );
    }

    #[test]
    fn uses_top_left_for_encoded_range() {
        let loc = extract_comment_location(None, Some("see #gid=7&range=B3%3AD5"));
        assert_eq!(
            loc,
            Some(CommentLocation {
                sheet_id: 7,
                row: 2,
                col: 1,
            })
        );
    }

    #[test]
    fn parses_deep_link_with_sheet_prefix() {
        let loc = extract_comment_location(None, Some("see #gid=3&range=Sheet1!B3"));
        assert_eq!(
            loc,
            Some(CommentLocation {
                sheet_id: 3,
                row: 2,
                col: 1,
            })
        );
    }

    #[test]
    fn returns_none_without_location() {
        assert_eq!(
            extract_comment_location(None, Some("just a plain comment")),
            None
        );
        assert_eq!(extract_comment_location(None, None), None);
        assert_eq!(
            extract_comment_location(Some("not-json"), Some("plain")),
            None
        );
    }

    #[test]
    fn row_col_a1_round_trip() {
        assert_eq!(row_col_to_a1(2, 1), "B3");
        assert_eq!(a1_to_row_col("B3"), Some((2, 1)));
        assert_eq!(encode_uri_component("B3:D5"), "B3%3AD5");
        assert_eq!(decode_uri_component("B3%3AD5"), "B3:D5");
    }
}
