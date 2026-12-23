use std::collections::HashSet;

use serde::Serialize;
use serde_json::{Value, json};

use crate::docs_helpers::{BatchUpdateOptions, execute_batch_update, find_tab_by_id};
use crate::error::{ToolError, ToolResult};
use crate::google::docs::DocsApi;
use crate::types::RgbColor;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractedTableCell {
    pub row_index: i64,
    pub column_index: i64,
    pub start_index: Option<i64>,
    pub end_index: Option<i64>,
    pub content_start_index: Option<i64>,
    pub content_end_index: Option<i64>,
    pub text: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractedTable {
    pub table_id: String,
    pub ordinal: usize,
    pub start_index: Option<i64>,
    pub end_index: Option<i64>,
    pub row_count: i64,
    pub column_count: i64,
    pub cells: Vec<ExtractedTableCell>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractedHeading {
    pub heading_text: String,
    pub heading_level: String,
    pub start_index: Option<i64>,
    pub end_index: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub table_id_following: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ExtractedTableColumnStyle {
    pub column_index: i64,
    pub width_pt: Option<f64>,
    pub width_type: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ExtractedTableRowStyle {
    pub row_index: i64,
    pub min_row_height_pt: Option<f64>,
    pub prevent_overflow: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct ExtractedTableCellStyle {
    pub row_index: i64,
    pub column_index: i64,
    pub background_color: Option<RgbColor>,
    pub content_alignment: Option<String>,
    pub padding_top_pt: Option<f64>,
    pub padding_bottom_pt: Option<f64>,
    pub padding_left_pt: Option<f64>,
    pub padding_right_pt: Option<f64>,
    pub border_top: Option<Value>,
    pub border_bottom: Option<Value>,
    pub border_left: Option<Value>,
    pub border_right: Option<Value>,
    pub has_bold_text: bool,
}

#[derive(Debug, Clone)]
pub struct ExtractedTableSnapshot {
    pub table_id: String,
    pub start_index: Option<i64>,
    pub end_index: Option<i64>,
    pub row_count: i64,
    pub column_count: i64,
    pub data: Vec<Vec<String>>,
    pub column_styles: Vec<ExtractedTableColumnStyle>,
    pub row_styles: Vec<ExtractedTableRowStyle>,
    pub cell_styles: Vec<ExtractedTableCellStyle>,
    pub pinned_header_rows_count: i64,
}

fn get_content_source<'a>(doc: &'a Value, tab_id: Option<&str>) -> &'a [Value] {
    if let Some(tid) = tab_id {
        return find_tab_by_id(doc, tid)
            .and_then(|t| t.get("documentTab"))
            .and_then(|dt| dt.get("body"))
            .and_then(|b| b.get("content"))
            .and_then(|c| c.as_array())
            .map(Vec::as_slice)
            .unwrap_or(&[]);
    }
    if let Some(arr) = doc
        .get("body")
        .and_then(|b| b.get("content"))
        .and_then(|c| c.as_array())
    {
        return arr;
    }
    doc.get("tabs")
        .and_then(|t| t.get(0))
        .and_then(|t| t.get("documentTab"))
        .and_then(|dt| dt.get("body"))
        .and_then(|b| b.get("content"))
        .and_then(|c| c.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn extract_paragraph_text(paragraph: &Value) -> String {
    let mut s = String::new();
    if let Some(pes) = paragraph.get("elements").and_then(|v| v.as_array()) {
        for pe in pes {
            if let Some(c) = pe
                .get("textRun")
                .and_then(|tr| tr.get("content"))
                .and_then(|v| v.as_str())
            {
                s.push_str(c);
            }
        }
    }
    s.trim_end_matches('\n').to_string()
}

fn extract_cell_text(content: &[Value]) -> String {
    let mut parts = Vec::new();
    for el in content {
        if let Some(p) = el.get("paragraph") {
            let t = extract_paragraph_text(p);
            if !t.is_empty() {
                parts.push(t);
            }
        }
        if let Some(rows) = el
            .get("table")
            .and_then(|t| t.get("tableRows"))
            .and_then(|r| r.as_array())
        {
            for row in rows {
                if let Some(cells) = row.get("tableCells").and_then(|c| c.as_array()) {
                    for cell in cells {
                        if let Some(cc) = cell.get("content").and_then(|c| c.as_array()) {
                            let t = extract_cell_text(cc);
                            if !t.is_empty() {
                                parts.push(t);
                            }
                        }
                    }
                }
            }
        }
    }
    parts.join("\n").trim().to_string()
}

fn extract_cell_content_range(content: &[Value]) -> (Option<i64>, Option<i64>) {
    let mut min_start: Option<i64> = None;
    let mut max_end: Option<i64> = None;

    fn visit(elements: &[Value], min_start: &mut Option<i64>, max_end: &mut Option<i64>) {
        for el in elements {
            if let Some(pes) = el
                .get("paragraph")
                .and_then(|p| p.get("elements"))
                .and_then(|e| e.as_array())
            {
                for pe in pes {
                    if let Some(s) = pe.get("startIndex").and_then(|v| v.as_i64()) {
                        *min_start = Some(min_start.map_or(s, |m| m.min(s)));
                    }
                    if let Some(e) = pe.get("endIndex").and_then(|v| v.as_i64()) {
                        *max_end = Some(max_end.map_or(e, |m| m.max(e)));
                    }
                }
            }
            if let Some(rows) = el
                .get("table")
                .and_then(|t| t.get("tableRows"))
                .and_then(|r| r.as_array())
            {
                for row in rows {
                    if let Some(cells) = row.get("tableCells").and_then(|c| c.as_array()) {
                        for cell in cells {
                            if let Some(cc) = cell.get("content").and_then(|c| c.as_array()) {
                                visit(cc, min_start, max_end);
                            }
                        }
                    }
                }
            }
        }
    }

    visit(content, &mut min_start, &mut max_end);
    (min_start, max_end)
}

fn dimension_to_pt(dim: Option<&Value>) -> Option<f64> {
    let d = dim?;
    if d.get("unit").and_then(|v| v.as_str()) != Some("PT") {
        return None;
    }
    let mag = d.get("magnitude").and_then(|v| v.as_f64())?;
    (mag != 0.0).then_some(mag)
}

fn parse_rgb(val: Option<&Value>) -> Option<RgbColor> {
    let obj = val?.as_object()?;
    Some(RgbColor {
        red: obj.get("red").and_then(|v| v.as_f64()).unwrap_or(0.0),
        green: obj.get("green").and_then(|v| v.as_f64()).unwrap_or(0.0),
        blue: obj.get("blue").and_then(|v| v.as_f64()).unwrap_or(0.0),
    })
}

pub fn extract_document_tables(doc: &Value, tab_id: Option<&str>) -> Vec<ExtractedTable> {
    let content = get_content_source(doc, tab_id);
    let tab_key = tab_id.unwrap_or("body");
    let mut tables = Vec::new();

    for el in content {
        let Some(rows) = el
            .get("table")
            .and_then(|t| t.get("tableRows"))
            .and_then(|r| r.as_array())
        else {
            continue;
        };

        let ordinal = tables.len();
        let mut cells = Vec::new();
        let mut col_count = 0i64;

        for (r_idx, row) in rows.iter().enumerate() {
            let row_cells = row
                .get("tableCells")
                .and_then(|c| c.as_array())
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            col_count = col_count.max(row_cells.len() as i64);

            for (c_idx, cell) in row_cells.iter().enumerate() {
                let cc = cell
                    .get("content")
                    .and_then(|c| c.as_array())
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let (cs, ce) = extract_cell_content_range(cc);
                cells.push(ExtractedTableCell {
                    row_index: r_idx as i64,
                    column_index: c_idx as i64,
                    start_index: cell.get("startIndex").and_then(|v| v.as_i64()),
                    end_index: cell.get("endIndex").and_then(|v| v.as_i64()),
                    content_start_index: cs,
                    content_end_index: ce,
                    text: extract_cell_text(cc),
                });
            }
        }

        tables.push(ExtractedTable {
            table_id: format!("table:{tab_key}:{ordinal}"),
            ordinal,
            start_index: el.get("startIndex").and_then(|v| v.as_i64()),
            end_index: el.get("endIndex").and_then(|v| v.as_i64()),
            row_count: rows.len() as i64,
            column_count: col_count,
            cells,
        });
    }

    tables
}

pub fn get_table_by_id(
    doc: &Value,
    table_id: &str,
    tab_id: Option<&str>,
) -> Option<ExtractedTable> {
    extract_document_tables(doc, tab_id)
        .into_iter()
        .find(|t| t.table_id == table_id)
}

pub fn extract_table_snapshot(
    doc: &Value,
    table_id: &str,
    tab_id: Option<&str>,
) -> Option<ExtractedTableSnapshot> {
    let content = get_content_source(doc, tab_id);
    let tab_key = tab_id.unwrap_or("body");
    let mut ordinal = 0usize;

    for el in content {
        let Some(table) = el.get("table") else {
            continue;
        };
        let Some(rows) = table.get("tableRows").and_then(|v| v.as_array()) else {
            continue;
        };
        let current_id = format!("table:{tab_key}:{ordinal}");
        ordinal += 1;
        if current_id != table_id {
            continue;
        }

        let mut data = Vec::new();
        let mut row_styles = Vec::new();
        let mut cell_styles = Vec::new();
        let mut pinned_header_rows_count = 0i64;

        for (r_idx, row) in rows.iter().enumerate() {
            let mut row_data = Vec::new();
            if let Some(rs) = row.get("tableRowStyle") {
                let is_header = rs
                    .get("tableHeader")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                row_styles.push(ExtractedTableRowStyle {
                    row_index: r_idx as i64,
                    min_row_height_pt: dimension_to_pt(rs.get("minRowHeight")),
                    prevent_overflow: rs.get("preventOverflow").and_then(|v| v.as_bool()),
                });
                if is_header && pinned_header_rows_count == r_idx as i64 {
                    pinned_header_rows_count += 1;
                }
            }

            let row_cells = row
                .get("tableCells")
                .and_then(|c| c.as_array())
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            for (c_idx, cell) in row_cells.iter().enumerate() {
                let cc = cell
                    .get("content")
                    .and_then(|c| c.as_array())
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                row_data.push(extract_cell_text(cc));

                let has_bold = cc.iter().any(|ce| {
                    ce.get("paragraph")
                        .and_then(|p| p.get("elements"))
                        .and_then(|e| e.as_array())
                        .is_some_and(|pes| {
                            pes.iter().any(|pe| {
                                pe.get("textRun")
                                    .and_then(|tr| tr.get("textStyle"))
                                    .and_then(|ts| ts.get("bold"))
                                    .and_then(|v| v.as_bool())
                                    == Some(true)
                            })
                        })
                });
                let style = cell.get("tableCellStyle");
                if style.is_some() || has_bold {
                    let ca = style
                        .and_then(|s| s.get("contentAlignment"))
                        .and_then(|v| v.as_str())
                        .filter(|s| {
                            matches!(
                                *s,
                                "TOP" | "MIDDLE" | "BOTTOM" | "CONTENT_ALIGNMENT_UNSPECIFIED"
                            )
                        })
                        .map(ToString::to_string);
                    cell_styles.push(ExtractedTableCellStyle {
                        row_index: r_idx as i64,
                        column_index: c_idx as i64,
                        background_color: parse_rgb(
                            style
                                .and_then(|s| s.get("backgroundColor"))
                                .and_then(|b| b.get("color"))
                                .and_then(|c| c.get("rgbColor")),
                        ),
                        content_alignment: ca,
                        padding_top_pt: dimension_to_pt(style.and_then(|s| s.get("paddingTop"))),
                        padding_bottom_pt: dimension_to_pt(
                            style.and_then(|s| s.get("paddingBottom")),
                        ),
                        padding_left_pt: dimension_to_pt(style.and_then(|s| s.get("paddingLeft"))),
                        padding_right_pt: dimension_to_pt(
                            style.and_then(|s| s.get("paddingRight")),
                        ),
                        border_top: style.and_then(|s| s.get("borderTop")).cloned(),
                        border_bottom: style.and_then(|s| s.get("borderBottom")).cloned(),
                        border_left: style.and_then(|s| s.get("borderLeft")).cloned(),
                        border_right: style.and_then(|s| s.get("borderRight")).cloned(),
                        has_bold_text: has_bold,
                    });
                }
            }
            data.push(row_data);
        }

        let column_styles = table
            .get("tableStyle")
            .and_then(|ts| ts.get("tableColumnProperties"))
            .and_then(|v| v.as_array())
            .map(|cols| {
                cols.iter()
                    .enumerate()
                    .map(|(idx, col)| ExtractedTableColumnStyle {
                        column_index: idx as i64,
                        width_pt: dimension_to_pt(col.get("width")),
                        width_type: col
                            .get("widthType")
                            .and_then(|v| v.as_str())
                            .map(ToString::to_string),
                    })
                    .collect()
            })
            .unwrap_or_default();

        let row_count = table
            .get("rows")
            .and_then(|v| v.as_i64())
            .unwrap_or(data.len() as i64);
        let col_count = table
            .get("columns")
            .and_then(|v| v.as_i64())
            .unwrap_or_else(|| data.iter().map(|r| r.len()).max().unwrap_or(0) as i64);

        return Some(ExtractedTableSnapshot {
            table_id: current_id,
            start_index: el.get("startIndex").and_then(|v| v.as_i64()),
            end_index: el.get("endIndex").and_then(|v| v.as_i64()),
            row_count,
            column_count: col_count,
            data,
            column_styles,
            row_styles,
            cell_styles,
            pinned_header_rows_count,
        });
    }

    None
}

pub fn find_headings(
    doc: &Value,
    headings: &[String],
    tab_id: Option<&str>,
) -> Vec<ExtractedHeading> {
    let content = get_content_source(doc, tab_id);
    let targets: HashSet<&str> = headings.iter().map(|h| h.trim()).collect();
    let tables = extract_document_tables(doc, tab_id);
    let mut results = Vec::new();
    let mut seen_tables = 0usize;

    for (idx, el) in content.iter().enumerate() {
        if el.get("table").and_then(|t| t.get("tableRows")).is_some() {
            seen_tables += 1;
            continue;
        }
        let Some(para) = el.get("paragraph") else {
            continue;
        };
        let Some(style) = para
            .get("paragraphStyle")
            .and_then(|ps| ps.get("namedStyleType"))
            .and_then(|v| v.as_str())
        else {
            continue;
        };
        if !style.starts_with("HEADING_") {
            continue;
        }
        let heading_text = extract_paragraph_text(para).trim().to_string();
        if !targets.contains(heading_text.as_str()) {
            continue;
        }

        let mut table_id_following = None;
        for next in &content[idx + 1..] {
            if next.get("table").and_then(|t| t.get("tableRows")).is_some() {
                table_id_following = tables.get(seen_tables).map(|t| t.table_id.clone());
                break;
            }
            if let Some(next_style) = next
                .get("paragraph")
                .and_then(|p| p.get("paragraphStyle"))
                .and_then(|ps| ps.get("namedStyleType"))
                .and_then(|v| v.as_str())
                && next_style.starts_with("HEADING_")
            {
                break;
            }
        }

        results.push(ExtractedHeading {
            heading_text,
            heading_level: style.to_string(),
            start_index: el.get("startIndex").and_then(|v| v.as_i64()),
            end_index: el.get("endIndex").and_then(|v| v.as_i64()),
            table_id_following,
        });
    }

    results
}

// ---------------------------------------------------------------------------
// Table Row Data Helpers
// ---------------------------------------------------------------------------

pub fn build_replace_table_cell_content_requests(
    cell: &ExtractedTableCell,
    next_value: &str,
    tab_id: Option<&str>,
) -> ToolResult<Vec<Value>> {
    let mut reqs = Vec::new();
    let insertion_index = cell
        .content_start_index
        .or(cell.start_index)
        .ok_or_else(|| {
            ToolError::user(format!(
                "Cell [row={}, col={}] does not have a writable insertion index.",
                cell.row_index, cell.column_index
            ))
        })?;

    if !cell.text.is_empty()
        && let (Some(cs), Some(ce)) = (cell.content_start_index, cell.content_end_index)
        && ce - 1 > cs
    {
        let mut range = json!({ "startIndex": cs, "endIndex": ce - 1 });
        if let Some(tid) = tab_id {
            range["tabId"] = json!(tid);
        }
        reqs.push(json!({ "deleteContentRange": { "range": range } }));
    }

    if !next_value.is_empty() {
        let mut loc = json!({ "index": insertion_index });
        if let Some(tid) = tab_id {
            loc["tabId"] = json!(tid);
        }
        reqs.push(json!({ "insertText": { "location": loc, "text": next_value } }));
    }

    Ok(reqs)
}

pub fn build_replace_table_row_requests(
    table: &ExtractedTable,
    row_index: i64,
    values: &[String],
    tab_id: Option<&str>,
) -> ToolResult<Vec<Value>> {
    if row_index < 0 || row_index >= table.row_count {
        return Err(ToolError::user(format!(
            "Row index {row_index} is out of bounds for table {} with {} rows.",
            table.table_id, table.row_count
        )));
    }
    if values.len() as i64 > table.column_count {
        return Err(ToolError::user(format!(
            "Received {} values for table {}, but the table only has {} columns.",
            values.len(),
            table.table_id,
            table.column_count
        )));
    }

    let mut row_cells: Vec<&ExtractedTableCell> = table
        .cells
        .iter()
        .filter(|c| c.row_index == row_index)
        .collect();
    row_cells.sort_by_key(|cell| std::cmp::Reverse(cell.column_index));

    let mut out = Vec::new();
    for cell in row_cells {
        let val = values
            .get(cell.column_index as usize)
            .map(String::as_str)
            .unwrap_or("");
        out.extend(build_replace_table_cell_content_requests(
            cell, val, tab_id,
        )?);
    }
    Ok(out)
}

pub async fn replace_table_row_data(
    docs: &DocsApi,
    document_id: &str,
    table: &ExtractedTable,
    row_index: i64,
    values: &[String],
    tab_id: Option<&str>,
) -> ToolResult<()> {
    let reqs = build_replace_table_row_requests(table, row_index, values, tab_id)?;
    if !reqs.is_empty() {
        execute_batch_update(docs, document_id, &reqs, BatchUpdateOptions::default()).await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Smart Chip Helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractedSmartChip {
    #[serde(rename = "type")]
    pub kind: String,
    pub start_index: Option<i64>,
    pub end_index: Option<i64>,
    pub text: Option<String>,
    pub properties: Value,
}

pub fn extract_smart_chips(doc: &Value, tab_id: Option<&str>) -> Vec<ExtractedSmartChip> {
    let content = get_content_source(doc, tab_id);
    let mut chips = Vec::new();

    fn visit(elements: &[Value], out: &mut Vec<ExtractedSmartChip>) {
        for el in elements {
            if let Some(pes) = el
                .get("paragraph")
                .and_then(|p| p.get("elements"))
                .and_then(|e| e.as_array())
            {
                for pe in pes {
                    let start = pe.get("startIndex").and_then(|v| v.as_i64());
                    let end = pe.get("endIndex").and_then(|v| v.as_i64());

                    if let Some(de) = pe.get("dateElement") {
                        let mut props = de
                            .get("dateElementProperties")
                            .and_then(|v| v.as_object())
                            .cloned()
                            .unwrap_or_default();
                        props.insert(
                            "dateId".into(),
                            de.get("dateId").cloned().unwrap_or(Value::Null),
                        );
                        out.push(ExtractedSmartChip {
                            kind: "date".into(),
                            start_index: start,
                            end_index: end,
                            text: de
                                .get("dateElementProperties")
                                .and_then(|p| p.get("displayText"))
                                .and_then(|v| v.as_str())
                                .map(ToString::to_string),
                            properties: Value::Object(props),
                        });
                    }

                    if let Some(rl) = pe.get("richLink") {
                        let mut props = rl
                            .get("richLinkProperties")
                            .and_then(|v| v.as_object())
                            .cloned()
                            .unwrap_or_default();
                        props.insert(
                            "richLinkId".into(),
                            rl.get("richLinkId").cloned().unwrap_or(Value::Null),
                        );
                        out.push(ExtractedSmartChip {
                            kind: "richLink".into(),
                            start_index: start,
                            end_index: end,
                            text: rl
                                .get("richLinkProperties")
                                .and_then(|p| p.get("title"))
                                .and_then(|v| v.as_str())
                                .map(ToString::to_string),
                            properties: Value::Object(props),
                        });
                    }

                    if let Some(person) = pe.get("person") {
                        let mut props = person
                            .get("personProperties")
                            .and_then(|v| v.as_object())
                            .cloned()
                            .unwrap_or_default();
                        props.insert(
                            "personId".into(),
                            person.get("personId").cloned().unwrap_or(Value::Null),
                        );
                        let pp = person.get("personProperties");
                        let text = pp
                            .and_then(|p| p.get("name"))
                            .and_then(|v| v.as_str())
                            .or_else(|| pp.and_then(|p| p.get("email")).and_then(|v| v.as_str()))
                            .map(ToString::to_string);
                        out.push(ExtractedSmartChip {
                            kind: "person".into(),
                            start_index: start,
                            end_index: end,
                            text,
                            properties: Value::Object(props),
                        });
                    }
                }
            }

            if let Some(rows) = el
                .get("table")
                .and_then(|t| t.get("tableRows"))
                .and_then(|r| r.as_array())
            {
                for row in rows {
                    if let Some(cells) = row.get("tableCells").and_then(|c| c.as_array()) {
                        for cell in cells {
                            if let Some(cc) = cell.get("content").and_then(|c| c.as_array()) {
                                visit(cc, out);
                            }
                        }
                    }
                }
            }
        }
    }

    visit(content, &mut chips);
    chips
}
