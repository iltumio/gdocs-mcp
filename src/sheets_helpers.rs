use std::sync::OnceLock;

use serde_json::{Value, json};

use crate::error::{ToolError, ToolResult};
use crate::google::GoogleApiError;
use crate::google::sheets::SheetsApi;
use crate::types::{RgbColor, hex_to_rgb_color};

pub fn map_sheets_err(err: GoogleApiError, spreadsheet_id: &str, action: &str) -> ToolError {
    if err.status == Some(404) {
        return ToolError::user(format!(
            "Spreadsheet not found (ID: {spreadsheet_id}). Check the ID."
        ));
    }
    if err.status == Some(403) {
        return ToolError::user(format!(
            "Permission denied for spreadsheet (ID: {spreadsheet_id}). Ensure you have access."
        ));
    }
    ToolError::user(format!("Failed to {action}: {}", err.message))
}

/// Zero-based index of a column given its letters. Sheets stops at column `ZZZ`.
pub fn col_letters_to_index(col: &str) -> ToolResult<i64> {
    if !(1..=3).contains(&col.len()) || !col.bytes().all(|b| b.is_ascii_alphabetic()) {
        return Err(ToolError::user(format!(
            "Invalid column: \"{col}\". Expected letters from \"A\" to \"ZZZ\"."
        )));
    }
    let number = col.bytes().fold(0, |n, b| {
        n * 26 + i64::from(b.to_ascii_uppercase() - b'A') + 1
    });
    Ok(number - 1)
}

/// Zero-based `[start, end)` indices of a column (`"A"`) or column range (`"A:C"`).
pub fn parse_columns(columns: &str) -> ToolResult<(i64, i64)> {
    let (first, last) = columns.split_once(':').unwrap_or((columns, columns));
    Ok((
        col_letters_to_index(first.trim())?,
        col_letters_to_index(last.trim())? + 1,
    ))
}

/// Parses a 1-based row number. The Sheets API takes 32-bit indices.
fn parse_row_number(row: &str) -> ToolResult<i64> {
    match row.parse::<i32>() {
        Ok(n) if n >= 1 => Ok(i64::from(n)),
        _ => Err(ToolError::user(format!(
            "Invalid row number: {row}. Rows start at 1."
        ))),
    }
}

pub fn a1_to_row_col(a1: &str) -> ToolResult<(i64, i64)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"(?i)^([A-Z]+)(\d+)$").unwrap());
    let caps = re.captures(a1).ok_or_else(|| {
        ToolError::user(format!(
            "Invalid A1 notation: {a1}. Expected format like \"A1\" or \"B2\""
        ))
    })?;
    let col = col_letters_to_index(&caps[1])?;
    let row = parse_row_number(&caps[2])? - 1;
    Ok((row, col))
}

pub fn row_col_to_a1(row: i64, col: i64) -> ToolResult<String> {
    if row < 0 || col < 0 {
        return Err(ToolError::user(format!(
            "Row and column indices must be non-negative. Got row: {row}, col: {col}"
        )));
    }
    let mut col_str = String::new();
    let mut col_num = col + 1;
    while col_num > 0 {
        col_num -= 1;
        let ch = (b'A' + (col_num % 26) as u8) as char;
        col_str.insert(0, ch);
        col_num /= 26;
    }
    Ok(format!("{col_str}{}", row + 1))
}

pub fn normalize_range(range: &str, sheet_name: Option<&str>) -> String {
    if range.contains('!') {
        return range.to_string();
    }
    if let Some(name) = sheet_name {
        return format!("{name}!{range}");
    }
    format!("Sheet1!{range}")
}

pub fn parse_range(range: &str) -> (Option<String>, String) {
    if let Some(idx) = range.find('!') {
        let raw_sheet = &range[..idx];
        let trimmed = raw_sheet
            .strip_prefix('\'')
            .and_then(|s| s.strip_suffix('\''))
            .unwrap_or(raw_sheet);
        (Some(trimmed.to_string()), range[idx + 1..].to_string())
    } else {
        (None, range.to_string())
    }
}

pub fn parse_a1_to_grid_range(a1_range: &str, sheet_id: i64) -> ToolResult<Value> {
    static ROW_RE: OnceLock<regex::Regex> = OnceLock::new();
    static COL_RE: OnceLock<regex::Regex> = OnceLock::new();
    static STD_RE: OnceLock<regex::Regex> = OnceLock::new();

    let row_re = ROW_RE.get_or_init(|| regex::Regex::new(r"^(\d+)(?::(\d+))?$").unwrap());
    if let Some(caps) = row_re.captures(a1_range) {
        let start_row: i64 = parse_row_number(&caps[1])? - 1;
        let end_row: i64 = caps
            .get(2)
            .map(|m| parse_row_number(m.as_str()))
            .transpose()?
            .unwrap_or(start_row + 1);
        return Ok(json!({
            "sheetId": sheet_id,
            "startRowIndex": start_row,
            "endRowIndex": end_row
        }));
    }

    let col_re = COL_RE.get_or_init(|| regex::Regex::new(r"(?i)^([A-Z]+)(?::([A-Z]+))?$").unwrap());
    if !a1_range.chars().any(|c| c.is_ascii_digit())
        && let Some(caps) = col_re.captures(a1_range)
    {
        let start_col = col_letters_to_index(&caps[1])?;
        let end_col = caps
            .get(2)
            .map(|m| col_letters_to_index(m.as_str()))
            .transpose()?
            .map_or(start_col + 1, |last| last + 1);
        return Ok(json!({
            "sheetId": sheet_id,
            "startColumnIndex": start_col,
            "endColumnIndex": end_col
        }));
    }

    let std_re = STD_RE
        .get_or_init(|| regex::Regex::new(r"(?i)^([A-Z]+)(\d+)(?::([A-Z]+)(\d+))?$").unwrap());
    let caps = std_re.captures(a1_range).ok_or_else(|| {
        ToolError::user(format!(
            "Invalid range format: \"{a1_range}\". Expected \"A1:B2\", \"1:1\" (whole row), or \"A:A\" (whole column)."
        ))
    })?;

    let start_col = col_letters_to_index(&caps[1])?;
    let start_row: i64 = parse_row_number(&caps[2])? - 1;
    let end_col = caps
        .get(3)
        .map(|m| col_letters_to_index(m.as_str()))
        .transpose()?
        .map_or(start_col + 1, |last| last + 1);
    let end_row: i64 = caps
        .get(4)
        .map(|m| parse_row_number(m.as_str()))
        .transpose()?
        .unwrap_or(start_row + 1);

    Ok(json!({
        "sheetId": sheet_id,
        "startRowIndex": start_row,
        "endRowIndex": end_row,
        "startColumnIndex": start_col,
        "endColumnIndex": end_col
    }))
}

pub fn hex_to_rgb(hex: &str) -> Option<RgbColor> {
    hex_to_rgb_color(hex)
}

pub async fn read_range(
    sheets: &SheetsApi,
    spreadsheet_id: &str,
    range: &str,
    value_render_option: &str,
) -> ToolResult<Value> {
    sheets
        .values_get(
            spreadsheet_id,
            range,
            &[("valueRenderOption", value_render_option.to_string())],
        )
        .await
        .map_err(|e| map_sheets_err(e, spreadsheet_id, "read range"))
}

pub async fn write_range(
    sheets: &SheetsApi,
    spreadsheet_id: &str,
    range: &str,
    values: &Value,
    value_input_option: &str,
) -> ToolResult<Value> {
    sheets
        .values_update(
            spreadsheet_id,
            range,
            &[("valueInputOption", value_input_option.to_string())],
            &json!({ "values": values }),
        )
        .await
        .map_err(|e| map_sheets_err(e, spreadsheet_id, "write range"))
}

pub async fn append_values(
    sheets: &SheetsApi,
    spreadsheet_id: &str,
    range: &str,
    values: &Value,
    value_input_option: &str,
) -> ToolResult<Value> {
    sheets
        .values_append(
            spreadsheet_id,
            range,
            &[
                ("valueInputOption", value_input_option.to_string()),
                ("insertDataOption", "INSERT_ROWS".to_string()),
            ],
            &json!({ "values": values }),
        )
        .await
        .map_err(|e| map_sheets_err(e, spreadsheet_id, "append values"))
}

pub async fn clear_range(
    sheets: &SheetsApi,
    spreadsheet_id: &str,
    range: &str,
) -> ToolResult<Value> {
    sheets
        .values_clear(spreadsheet_id, range)
        .await
        .map_err(|e| map_sheets_err(e, spreadsheet_id, "clear range"))
}

pub async fn get_spreadsheet_metadata(
    sheets: &SheetsApi,
    spreadsheet_id: &str,
) -> ToolResult<Value> {
    sheets
        .get(spreadsheet_id, &[("includeGridData", "false".to_string())])
        .await
        .map_err(|e| map_sheets_err(e, spreadsheet_id, "get spreadsheet metadata"))
}

pub async fn add_sheet(
    sheets: &SheetsApi,
    spreadsheet_id: &str,
    sheet_title: &str,
) -> ToolResult<Value> {
    sheets
        .batch_update(
            spreadsheet_id,
            &[json!({
                "addSheet": {
                    "properties": { "title": sheet_title }
                }
            })],
        )
        .await
        .map_err(|e| map_sheets_err(e, spreadsheet_id, "add sheet"))
}

pub async fn resolve_sheet_id(
    sheets: &SheetsApi,
    spreadsheet_id: &str,
    sheet_name: Option<&str>,
) -> ToolResult<i64> {
    let metadata = get_spreadsheet_metadata(sheets, spreadsheet_id).await?;
    let sheet_list = metadata
        .get("sheets")
        .and_then(|v| v.as_array())
        .ok_or_else(|| ToolError::user("Spreadsheet has no sheets."))?;

    if let Some(name) = sheet_name {
        for s in sheet_list {
            if s.get("properties")
                .and_then(|p| p.get("title"))
                .and_then(|v| v.as_str())
                == Some(name)
                && let Some(id) = s
                    .get("properties")
                    .and_then(|p| p.get("sheetId"))
                    .and_then(|v| v.as_i64())
            {
                return Ok(id);
            }
        }
        return Err(ToolError::user(format!(
            "Sheet \"{name}\" not found in spreadsheet."
        )));
    }

    sheet_list
        .first()
        .and_then(|s| s.get("properties"))
        .and_then(|p| p.get("sheetId"))
        .and_then(|v| v.as_i64())
        .ok_or_else(|| ToolError::user("Spreadsheet has no sheets."))
}

pub struct CellFormatInput {
    pub background_color: Option<RgbColor>,
    pub foreground_color: Option<RgbColor>,
    pub font_size: Option<f64>,
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub horizontal_alignment: Option<String>,
    pub vertical_alignment: Option<String>,
    pub wrap_strategy: Option<String>,
    pub number_format: Option<(String, Option<String>)>,
}

pub async fn format_cells(
    sheets: &SheetsApi,
    spreadsheet_id: &str,
    range: &str,
    fmt: &CellFormatInput,
) -> ToolResult<Value> {
    let (sheet_name, a1_range) = parse_range(range);
    let sheet_id = resolve_sheet_id(sheets, spreadsheet_id, sheet_name.as_deref()).await?;
    let grid_range = parse_a1_to_grid_range(&a1_range, sheet_id)?;

    let mut uef = serde_json::Map::new();
    if let Some(ref bg) = fmt.background_color {
        uef.insert(
            "backgroundColor".into(),
            json!({ "red": bg.red, "green": bg.green, "blue": bg.blue, "alpha": 1.0 }),
        );
    }

    let mut tf = serde_json::Map::new();
    if let Some(ref fg) = fmt.foreground_color {
        tf.insert(
            "foregroundColor".into(),
            json!({ "red": fg.red, "green": fg.green, "blue": fg.blue, "alpha": 1.0 }),
        );
    }
    if let Some(fs) = fmt.font_size {
        tf.insert("fontSize".into(), json!(fs));
    }
    if let Some(b) = fmt.bold {
        tf.insert("bold".into(), json!(b));
    }
    if let Some(i) = fmt.italic {
        tf.insert("italic".into(), json!(i));
    }
    if !tf.is_empty() {
        uef.insert("textFormat".into(), Value::Object(tf));
    }
    if let Some(ref ha) = fmt.horizontal_alignment {
        uef.insert("horizontalAlignment".into(), json!(ha));
    }
    if let Some(ref va) = fmt.vertical_alignment {
        uef.insert("verticalAlignment".into(), json!(va));
    }
    if let Some(ref ws) = fmt.wrap_strategy {
        uef.insert("wrapStrategy".into(), json!(ws));
    }
    if let Some((ref nf_type, ref pattern)) = fmt.number_format {
        uef.insert(
            "numberFormat".into(),
            json!({ "type": nf_type, "pattern": pattern.as_deref().unwrap_or("") }),
        );
    }

    let mut fields = vec![
        "backgroundColor",
        "textFormat",
        "horizontalAlignment",
        "verticalAlignment",
        "wrapStrategy",
    ];
    if fmt.number_format.is_some() {
        fields.push("numberFormat");
    }

    sheets
        .batch_update(
            spreadsheet_id,
            &[json!({
                "repeatCell": {
                    "range": grid_range,
                    "cell": { "userEnteredFormat": Value::Object(uef) },
                    "fields": format!("userEnteredFormat({})", fields.join(","))
                }
            })],
        )
        .await
        .map_err(|e| map_sheets_err(e, spreadsheet_id, "format cells"))
}

pub async fn set_cell_note(
    sheets: &SheetsApi,
    spreadsheet_id: &str,
    range: &str,
    note: Option<&str>,
) -> ToolResult<Value> {
    let (sheet_name, a1_range) = parse_range(range);
    let sheet_id = resolve_sheet_id(sheets, spreadsheet_id, sheet_name.as_deref()).await?;
    let grid_range = parse_a1_to_grid_range(&a1_range, sheet_id)?;

    sheets
        .batch_update(
            spreadsheet_id,
            &[json!({
                "repeatCell": {
                    "range": grid_range,
                    "cell": { "note": note },
                    "fields": "note"
                }
            })],
        )
        .await
        .map_err(|e| map_sheets_err(e, spreadsheet_id, "set cell note"))
}

pub async fn freeze_rows_and_columns(
    sheets: &SheetsApi,
    spreadsheet_id: &str,
    sheet_name: Option<&str>,
    frozen_rows: Option<i64>,
    frozen_columns: Option<i64>,
) -> ToolResult<Value> {
    let sheet_id = resolve_sheet_id(sheets, spreadsheet_id, sheet_name).await?;
    let mut gp = serde_json::Map::new();
    let mut fields = Vec::new();
    if let Some(r) = frozen_rows {
        gp.insert("frozenRowCount".into(), json!(r));
        fields.push("gridProperties.frozenRowCount");
    }
    if let Some(c) = frozen_columns {
        gp.insert("frozenColumnCount".into(), json!(c));
        fields.push("gridProperties.frozenColumnCount");
    }
    sheets
        .batch_update(
            spreadsheet_id,
            &[json!({
                "updateSheetProperties": {
                    "properties": {
                        "sheetId": sheet_id,
                        "gridProperties": Value::Object(gp)
                    },
                    "fields": fields.join(",")
                }
            })],
        )
        .await
        .map_err(|e| map_sheets_err(e, spreadsheet_id, "freeze rows/columns"))
}

pub async fn set_dropdown_validation(
    sheets: &SheetsApi,
    spreadsheet_id: &str,
    range: &str,
    values: Option<&[String]>,
    strict: bool,
    input_message: Option<&str>,
) -> ToolResult<Value> {
    let (sheet_name, a1_range) = parse_range(range);
    let sheet_id = resolve_sheet_id(sheets, spreadsheet_id, sheet_name.as_deref()).await?;
    let grid_range = parse_a1_to_grid_range(&a1_range, sheet_id)?;

    let mut body = json!({ "range": grid_range });
    if let Some(vals) = values
        && !vals.is_empty()
    {
        let cond_vals: Vec<Value> = vals
            .iter()
            .map(|v| json!({ "userEnteredValue": v }))
            .collect();
        body["rule"] = json!({
            "condition": { "type": "ONE_OF_LIST", "values": cond_vals },
            "showCustomUi": true,
            "strict": strict,
            "inputMessage": input_message
        });
    }

    sheets
        .batch_update(spreadsheet_id, &[json!({ "setDataValidation": body })])
        .await
        .map_err(|e| map_sheets_err(e, spreadsheet_id, "set dropdown validation"))
}

pub async fn set_column_widths(
    sheets: &SheetsApi,
    spreadsheet_id: &str,
    sheet_name: Option<&str>,
    column_widths: &[(String, i64)],
) -> ToolResult<Value> {
    let sheet_id = resolve_sheet_id(sheets, spreadsheet_id, sheet_name).await?;
    let requests: Vec<Value> = column_widths
        .iter()
        .map(|(col, width)| {
            let (start_index, end_index) = parse_columns(col)?;
            Ok(json!({
                "updateDimensionProperties": {
                    "range": {
                        "sheetId": sheet_id,
                        "dimension": "COLUMNS",
                        "startIndex": start_index,
                        "endIndex": end_index
                    },
                    "properties": { "pixelSize": width },
                    "fields": "pixelSize"
                }
            }))
        })
        .collect::<ToolResult<_>>()?;

    sheets
        .batch_update(spreadsheet_id, &requests)
        .await
        .map_err(|e| map_sheets_err(e, spreadsheet_id, "set column widths"))
}

pub async fn add_conditional_format_rule(
    sheets: &SheetsApi,
    spreadsheet_id: &str,
    ranges: &[Value],
    condition_type: &str,
    condition_values: &[Value],
    format: &Value,
) -> ToolResult<()> {
    sheets
        .batch_update(
            spreadsheet_id,
            &[json!({
                "addConditionalFormatRule": {
                    "rule": {
                        "ranges": ranges,
                        "booleanRule": {
                            "condition": {
                                "type": condition_type,
                                "values": condition_values
                            },
                            "format": format
                        }
                    },
                    "index": 0
                }
            })],
        )
        .await
        .map_err(|e| map_sheets_err(e, spreadsheet_id, "add conditional format rule"))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Tables Helpers
// ---------------------------------------------------------------------------

pub struct ResolvedTable {
    pub table: Value,
    pub sheet_id: i64,
    pub sheet_name: String,
}

pub async fn resolve_table_identifier(
    sheets: &SheetsApi,
    spreadsheet_id: &str,
    table_identifier: &str,
) -> ToolResult<ResolvedTable> {
    let metadata = get_spreadsheet_metadata(sheets, spreadsheet_id).await?;
    let target_lower = table_identifier.to_ascii_lowercase();

    if let Some(sheet_list) = metadata.get("sheets").and_then(|v| v.as_array()) {
        for sheet in sheet_list {
            let Some(sheet_id) = sheet
                .get("properties")
                .and_then(|p| p.get("sheetId"))
                .and_then(|v| v.as_i64())
            else {
                continue;
            };
            let sheet_name = sheet
                .get("properties")
                .and_then(|p| p.get("title"))
                .and_then(|v| v.as_str())
                .unwrap_or("Unknown")
                .to_string();
            if let Some(tables) = sheet.get("tables").and_then(|v| v.as_array()) {
                for table in tables {
                    let id_match =
                        table.get("tableId").and_then(|v| v.as_str()) == Some(table_identifier);
                    let name_match = table
                        .get("name")
                        .and_then(|v| v.as_str())
                        .is_some_and(|n| n.to_ascii_lowercase() == target_lower);
                    if id_match || name_match {
                        return Ok(ResolvedTable {
                            table: table.clone(),
                            sheet_id,
                            sheet_name,
                        });
                    }
                }
            }
        }
    }

    Err(ToolError::user(format!(
        "Table \"{table_identifier}\" not found in spreadsheet. Use listTables to see available tables."
    )))
}

pub async fn list_all_tables(
    sheets: &SheetsApi,
    spreadsheet_id: &str,
    sheet_name_filter: Option<&str>,
) -> ToolResult<Vec<ResolvedTable>> {
    let metadata = get_spreadsheet_metadata(sheets, spreadsheet_id).await?;
    let mut out = Vec::new();

    if let Some(sheet_list) = metadata.get("sheets").and_then(|v| v.as_array()) {
        for sheet in sheet_list {
            let Some(sheet_id) = sheet
                .get("properties")
                .and_then(|p| p.get("sheetId"))
                .and_then(|v| v.as_i64())
            else {
                continue;
            };
            let sheet_name = sheet
                .get("properties")
                .and_then(|p| p.get("title"))
                .and_then(|v| v.as_str())
                .unwrap_or("Unknown")
                .to_string();
            if let Some(filter) = sheet_name_filter
                && sheet_name != filter
            {
                continue;
            }
            if let Some(tables) = sheet.get("tables").and_then(|v| v.as_array()) {
                for table in tables {
                    out.push(ResolvedTable {
                        table: table.clone(),
                        sheet_id,
                        sheet_name: sheet_name.clone(),
                    });
                }
            }
        }
    }
    Ok(out)
}

pub async fn create_table_helper(
    sheets: &SheetsApi,
    spreadsheet_id: &str,
    name: &str,
    range: Value,
    column_properties: Option<Value>,
) -> ToolResult<Value> {
    let mut table_obj = json!({ "name": name, "range": range });
    if let Some(cp) = column_properties {
        table_obj["columnProperties"] = cp;
    }
    let resp = sheets
        .batch_update(
            spreadsheet_id,
            &[json!({ "addTable": { "table": table_obj } })],
        )
        .await
        .map_err(|e| map_sheets_err(e, spreadsheet_id, "create table"))?;

    resp.get("replies")
        .and_then(|r| r.get(0))
        .and_then(|r| r.get("addTable"))
        .and_then(|a| a.get("table"))
        .cloned()
        .ok_or_else(|| ToolError::user("Failed to create table - no table returned in response."))
}

pub async fn delete_table_helper(
    sheets: &SheetsApi,
    spreadsheet_id: &str,
    table_id: &str,
) -> ToolResult<()> {
    sheets
        .batch_update(
            spreadsheet_id,
            &[json!({ "deleteTable": { "tableId": table_id } })],
        )
        .await
        .map_err(|e| map_sheets_err(e, spreadsheet_id, "delete table"))?;
    Ok(())
}

pub async fn update_table_range_helper(
    sheets: &SheetsApi,
    spreadsheet_id: &str,
    table_id: &str,
    new_range: Value,
) -> ToolResult<Value> {
    sheets
        .batch_update(
            spreadsheet_id,
            &[json!({
                "updateTable": {
                    "table": { "tableId": table_id, "range": new_range },
                    "fields": "range"
                }
            })],
        )
        .await
        .map_err(|e| map_sheets_err(e, spreadsheet_id, "update table range"))?;

    let resolved = resolve_table_identifier(sheets, spreadsheet_id, table_id).await?;
    Ok(resolved.table)
}

pub async fn append_to_table_helper(
    sheets: &SheetsApi,
    spreadsheet_id: &str,
    table_id: &str,
    values: &Value,
    value_input_option: &str,
) -> ToolResult<(usize, String)> {
    let resolved = resolve_table_identifier(sheets, spreadsheet_id, table_id).await?;
    let range_obj = resolved
        .table
        .get("range")
        .ok_or_else(|| ToolError::user("Table does not have a range defined."))?;

    let start_row = range_obj
        .get("endRowIndex")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let start_col = range_obj
        .get("startColumnIndex")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let end_col = range_obj
        .get("endColumnIndex")
        .and_then(|v| v.as_i64())
        .unwrap_or(1);

    let row_count = values.as_array().map(|a| a.len()).unwrap_or(0);
    let a1_start = row_col_to_a1(start_row, start_col)?;
    let a1_end = row_col_to_a1(
        start_row + (row_count as i64).saturating_sub(1),
        (end_col - 1).max(0),
    )?;
    let target_range = format!("{}!{a1_start}:{a1_end}", resolved.sheet_name);

    let resp = append_values(
        sheets,
        spreadsheet_id,
        &target_range,
        values,
        value_input_option,
    )
    .await?;
    let updated_range = resp
        .get("updates")
        .and_then(|u| u.get("updatedRange"))
        .and_then(|v| v.as_str())
        .unwrap_or(&target_range)
        .to_string();

    Ok((row_count, updated_range))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a1_conversions() {
        assert_eq!(a1_to_row_col("A1").unwrap(), (0, 0));
        assert_eq!(a1_to_row_col("Z10").unwrap(), (9, 25));
        assert_eq!(a1_to_row_col("AA1").unwrap(), (0, 26));
        assert_eq!(row_col_to_a1(0, 0).unwrap(), "A1");
        assert_eq!(row_col_to_a1(0, 26).unwrap(), "AA1");
        assert_eq!(
            parse_range("'My Sheet'!A1:B2"),
            (Some("My Sheet".into()), "A1:B2".into())
        );
    }

    #[test]
    fn grid_range_parsing() {
        let std = parse_a1_to_grid_range("B2:D5", 0).unwrap();
        assert_eq!(std["startRowIndex"], 1);
        assert_eq!(std["endRowIndex"], 5);
        assert_eq!(std["startColumnIndex"], 1);
        assert_eq!(std["endColumnIndex"], 4);

        let whole_row = parse_a1_to_grid_range("1:3", 7).unwrap();
        assert_eq!(whole_row["startRowIndex"], 0);
        assert_eq!(whole_row["endRowIndex"], 3);
        assert!(whole_row.get("startColumnIndex").is_none());

        let whole_col = parse_a1_to_grid_range("A:C", 7).unwrap();
        assert_eq!(whole_col["startColumnIndex"], 0);
        assert_eq!(whole_col["endColumnIndex"], 3);
        assert!(whole_col.get("startRowIndex").is_none());
    }

    #[test]
    fn invalid_columns_and_rows_are_errors() {
        assert_eq!(col_letters_to_index("zzz").unwrap(), 18_277);
        assert_eq!(parse_columns("B").unwrap(), (1, 2));
        assert_eq!(parse_columns("A : C").unwrap(), (0, 3));
        for bad in ["", "1", "A1", "é", "A B", "AAAA", "A:", ":A", "A:B:C"] {
            assert!(parse_columns(bad).is_err(), "{bad:?}");
        }
        for bad in [
            "A0",
            "0",
            "0:1",
            "A1:B0",
            "A99999999999999999999",
            "1:99999999999999999999",
            "AAAA1",
            "AAAA",
        ] {
            assert!(parse_a1_to_grid_range(bad, 0).is_err(), "{bad:?}");
        }
        assert!(a1_to_row_col("A0").is_err());
    }
}
