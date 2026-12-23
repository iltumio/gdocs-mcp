use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use serde_json::{Value, json};

use crate::docs_helpers::{
    build_update_paragraph_style_request, build_update_text_style_request, utf16_len,
};
use crate::error::ToolResult;
use crate::types::{ParagraphStyleArgs, TextStyleArgs};

const CODE_FONT_FAMILY: &str = "Roboto Mono";
const CODE_TEXT_HEX: &str = "#188038";
const CODE_BACKGROUND_HEX: &str = "#F1F3F4";

const CODE_BLOCK_BG_R: f64 = 0.937;
const CODE_BLOCK_BG_G: f64 = 0.945;
const CODE_BLOCK_BG_B: f64 = 0.953;

const CODE_BLOCK_BORDER_R: f64 = 0.855;
const CODE_BLOCK_BORDER_G: f64 = 0.863;
const CODE_BLOCK_BORDER_B: f64 = 0.878;

// Verified Google Docs API offsets for 1x1 table inserted at T:
// T = auto newline, T+1 = table, T+2 = row, T+3 = cell, T+4 = cell paragraph
const CELL_CONTENT_OFFSET: i64 = 4;
const EMPTY_1X1_TABLE_SIZE: i64 = 6;

#[derive(Debug, Default, Clone, Copy)]
pub struct ConversionOptions {
    pub first_heading_as_title: bool,
}

#[derive(Debug, Default, Clone)]
struct FormattingState {
    bold: Option<bool>,
    italic: Option<bool>,
    strikethrough: Option<bool>,
    link: Option<String>,
    code: Option<bool>,
}

impl FormattingState {
    fn has_any(&self) -> bool {
        self.bold == Some(true)
            || self.italic == Some(true)
            || self.strikethrough == Some(true)
            || self.code == Some(true)
            || self.link.is_some()
    }
}

struct TextRange {
    start_index: i64,
    end_index: i64,
    formatting: FormattingState,
}

struct ParagraphRange {
    start_index: i64,
    end_index: i64,
    named_style_type: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ListKind {
    Bullet,
    Ordered,
}

struct ListState {
    kind: ListKind,
    level: usize,
}

struct PendingListItem {
    start_index: i64,
    end_index: Option<i64>,
    bullet_preset: &'static str,
    task_prefix_processed: bool,
    /// Where the item's own text begins, after the nesting tabs.
    content_start: i64,
}

struct CodeBlockRange {
    table_start_index: i64,
    text_start_index: i64,
    text_end_index: i64,
}

struct TableCellData {
    text: String,
    utf16_len: i64,
    is_header: bool,
    text_ranges: Vec<TextRange>,
}

struct TableState {
    rows: Vec<Vec<TableCellData>>,
    current_row: Vec<TableCellData>,
    in_header: bool,
    current_cell: Option<TableCellData>,
}

struct ConversionContext<'a> {
    current_index: i64,
    insert_requests: Vec<Value>,
    format_requests: Vec<Value>,
    text_ranges: Vec<TextRange>,
    formatting_stack: Vec<FormattingState>,
    list_stack: Vec<ListState>,
    paragraph_ranges: Vec<ParagraphRange>,
    normal_paragraph_ranges: Vec<(i64, i64)>,
    list_spacing_ranges: Vec<(i64, i64)>,
    pending_list_items: Vec<PendingListItem>,
    open_list_item_stack: Vec<usize>,
    hr_ranges: Vec<(i64, i64)>,
    code_block_ranges: Vec<CodeBlockRange>,
    table_state: Option<TableState>,
    in_table_cell: bool,
    in_code_block: bool,
    code_block_buf: String,
    html_block_buf: String,
    tab_id: Option<&'a str>,
    current_paragraph_start: Option<i64>,
    current_heading_level: Option<usize>,
    title_consumed: bool,
    first_heading_as_title: bool,
}

impl<'a> ConversionContext<'a> {
    fn last_insert_ends_with_newline(&self) -> bool {
        self.insert_requests
            .last()
            .and_then(|r| r.get("insertText"))
            .and_then(|it| it.get("text"))
            .and_then(|v| v.as_str())
            .is_some_and(|s| s.ends_with('\n'))
    }

    fn insert_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let mut loc = json!({ "index": self.current_index });
        if let Some(tid) = self.tab_id {
            loc["tabId"] = json!(tid);
        }
        self.insert_requests.push(json!({
            "insertText": {
                "location": loc,
                "text": text
            }
        }));
        self.current_index += utf16_len(text);
    }

    fn merge_formatting(&self) -> FormattingState {
        let mut merged = FormattingState::default();
        for s in &self.formatting_stack {
            if s.bold.is_some() {
                merged.bold = s.bold;
            }
            if s.italic.is_some() {
                merged.italic = s.italic;
            }
            if s.strikethrough.is_some() {
                merged.strikethrough = s.strikethrough;
            }
            if s.code.is_some() {
                merged.code = s.code;
            }
            if s.link.is_some() {
                merged.link = s.link.clone();
            }
        }
        merged
    }

    fn pop_formatting(&mut self, pred: impl Fn(&FormattingState) -> bool) {
        for i in (0..self.formatting_stack.len()).rev() {
            if pred(&self.formatting_stack[i]) {
                self.formatting_stack.remove(i);
                break;
            }
        }
    }

    fn emit_text(&mut self, mut text: &str) {
        if text.is_empty() {
            return;
        }

        if self.in_code_block {
            self.code_block_buf.push_str(text);
            return;
        }

        if self.in_table_cell {
            let formatting = self.merge_formatting();
            if let Some(ref mut ts) = self.table_state
                && let Some(ref mut cell) = ts.current_cell
            {
                let start = cell.utf16_len;
                cell.text.push_str(text);
                cell.utf16_len += utf16_len(text);
                if formatting.has_any() {
                    cell.text_ranges.push(TextRange {
                        start_index: start,
                        end_index: cell.utf16_len,
                        formatting,
                    });
                }
                return;
            }
        }

        if let Some(&open_idx) = self.open_list_item_stack.last()
            && !self.pending_list_items[open_idx].task_prefix_processed
        {
            self.pending_list_items[open_idx].task_prefix_processed = true;
            if let Some(rest) = strip_task_prefix(text) {
                self.pending_list_items[open_idx].bullet_preset = "BULLET_CHECKBOX";
                text = rest;
                if text.is_empty() {
                    return;
                }
            }
        }

        let start = self.current_index;
        self.insert_text(text);
        let end = self.current_index;

        let formatting = self.merge_formatting();
        if formatting.has_any() && end > start {
            self.text_ranges.push(TextRange {
                start_index: start,
                end_index: end,
                formatting,
            });
        }
    }

    /// Ends the current paragraph and extends the open list item over it.
    fn close_paragraph(&mut self) {
        if !self.last_insert_ends_with_newline() {
            self.insert_text("\n");
        }
        if let Some(&open_idx) = self.open_list_item_stack.last() {
            let end = if self.last_insert_ends_with_newline() {
                self.current_index - 1
            } else {
                self.current_index
            };
            let item = &mut self.pending_list_items[open_idx];
            if end > item.start_index {
                item.end_index = Some(end);
            }
        }
        if let Some(start) = self.current_paragraph_start.take()
            && self.list_stack.is_empty()
        {
            self.normal_paragraph_ranges
                .push((start, self.current_index));
        }
    }

    /// Ends the text of a tight list item. The parser emits no paragraph events
    /// for it, so it must be closed before a nested block or the item's end.
    fn close_tight_item_text(&mut self) {
        if let Some(&open_idx) = self.open_list_item_stack.last()
            && self.current_index > self.pending_list_items[open_idx].content_start
            && !self.last_insert_ends_with_newline()
        {
            self.close_paragraph();
        }
    }

    /// Writes an HTML block as literal text: lines are joined like soft breaks
    /// and blank lines separate paragraphs.
    fn flush_html_block(&mut self) {
        let html = std::mem::take(&mut self.html_block_buf);
        let lines: Vec<&str> = html.lines().map(str::trim).collect();
        for paragraph in lines.split(|line| line.is_empty()) {
            if paragraph.is_empty() {
                continue;
            }
            if self.list_stack.is_empty() {
                self.current_paragraph_start = Some(self.current_index);
            }
            self.emit_text(&paragraph.join(" "));
            self.close_paragraph();
        }
    }

    fn flush_code_block(&mut self) {
        let normalized = self
            .code_block_buf
            .strip_suffix('\n')
            .unwrap_or(&self.code_block_buf)
            .to_string();
        self.code_block_buf.clear();

        if !self.insert_requests.is_empty() && !self.last_insert_ends_with_newline() {
            self.insert_text("\n");
        }

        let table_start_index = self.current_index;
        let mut table_loc = json!({ "index": table_start_index });
        if let Some(tid) = self.tab_id {
            table_loc["tabId"] = json!(tid);
        }
        self.insert_requests.push(json!({
            "insertTable": {
                "location": table_loc,
                "rows": 1,
                "columns": 1
            }
        }));

        let cell_content_index = table_start_index + CELL_CONTENT_OFFSET;
        let text_len_u16 = utf16_len(&normalized);
        if text_len_u16 > 0 {
            let mut cell_loc = json!({ "index": cell_content_index });
            if let Some(tid) = self.tab_id {
                cell_loc["tabId"] = json!(tid);
            }
            self.insert_requests.push(json!({
                "insertText": {
                    "location": cell_loc,
                    "text": normalized
                }
            }));
        }

        self.code_block_ranges.push(CodeBlockRange {
            table_start_index,
            text_start_index: cell_content_index,
            text_end_index: cell_content_index + text_len_u16,
        });

        self.current_index = table_start_index + EMPTY_1X1_TABLE_SIZE + text_len_u16;
        self.insert_text("\n");
    }

    fn flush_table(&mut self, table_state: TableState) -> ToolResult<()> {
        let rows = table_state.rows;
        if rows.is_empty() {
            return Ok(());
        }
        let num_rows = rows.len() as i64;
        let num_cols = rows.iter().map(|r| r.len()).max().unwrap_or(0) as i64;
        if num_cols == 0 {
            return Ok(());
        }

        if !self.insert_requests.is_empty() && !self.last_insert_ends_with_newline() {
            self.insert_text("\n");
        }

        let table_start_index = self.current_index;
        let mut table_loc = json!({ "index": table_start_index });
        if let Some(tid) = self.tab_id {
            table_loc["tabId"] = json!(tid);
        }
        self.insert_requests.push(json!({
            "insertTable": {
                "location": table_loc,
                "rows": num_rows,
                "columns": num_cols
            }
        }));

        let mut cumulative_u16 = 0i64;
        for (r, row) in rows.iter().enumerate() {
            for c in 0..(num_cols as usize) {
                let Some(cell) = row.get(c) else { continue };
                if cell.text.is_empty() {
                    continue;
                }
                let base_idx =
                    table_start_index + 4 + (r as i64) * (1 + 2 * num_cols) + 2 * (c as i64);
                let adjusted_idx = base_idx + cumulative_u16;

                let mut cell_loc = json!({ "index": adjusted_idx });
                if let Some(tid) = self.tab_id {
                    cell_loc["tabId"] = json!(tid);
                }
                self.insert_requests.push(json!({
                    "insertText": {
                        "location": cell_loc,
                        "text": cell.text
                    }
                }));

                for range in &cell.text_ranges {
                    let abs_start = adjusted_idx + range.start_index;
                    let abs_end = adjusted_idx + range.end_index;
                    if range.formatting.bold == Some(true)
                        || range.formatting.italic == Some(true)
                        || range.formatting.strikethrough == Some(true)
                        || range.formatting.code == Some(true)
                    {
                        let style = TextStyleArgs {
                            bold: range.formatting.bold,
                            italic: range.formatting.italic,
                            strikethrough: range.formatting.strikethrough,
                            font_family: (range.formatting.code == Some(true))
                                .then(|| CODE_FONT_FAMILY.to_string()),
                            foreground_color: (range.formatting.code == Some(true))
                                .then(|| CODE_TEXT_HEX.to_string()),
                            background_color: (range.formatting.code == Some(true))
                                .then(|| CODE_BACKGROUND_HEX.to_string()),
                            ..Default::default()
                        };
                        if let Some(built) = build_update_text_style_request(
                            abs_start,
                            abs_end,
                            &style,
                            self.tab_id,
                        )? {
                            self.format_requests.push(built.request);
                        }
                    }
                    if let Some(ref link) = range.formatting.link {
                        let style = TextStyleArgs {
                            link_url: Some(link.clone()),
                            ..Default::default()
                        };
                        if let Some(built) = build_update_text_style_request(
                            abs_start,
                            abs_end,
                            &style,
                            self.tab_id,
                        )? {
                            self.format_requests.push(built.request);
                        }
                    }
                }

                if cell.is_header && cell.utf16_len > 0 {
                    let style = TextStyleArgs {
                        bold: Some(true),
                        ..Default::default()
                    };
                    if let Some(built) = build_update_text_style_request(
                        adjusted_idx,
                        adjusted_idx + cell.utf16_len,
                        &style,
                        self.tab_id,
                    )? {
                        self.format_requests.push(built.request);
                    }
                }

                cumulative_u16 += cell.utf16_len;
            }
        }

        let empty_table_size = 3 + num_rows * (1 + 2 * num_cols);
        self.current_index = table_start_index + empty_table_size + cumulative_u16;
        self.insert_text("\n");
        Ok(())
    }

    fn finalize_formatting(&mut self) -> ToolResult<()> {
        // 1. Character-level styles
        for range in &self.text_ranges {
            if range.formatting.bold == Some(true)
                || range.formatting.italic == Some(true)
                || range.formatting.strikethrough == Some(true)
                || range.formatting.code == Some(true)
            {
                let style = TextStyleArgs {
                    bold: range.formatting.bold,
                    italic: range.formatting.italic,
                    strikethrough: range.formatting.strikethrough,
                    font_family: (range.formatting.code == Some(true))
                        .then(|| CODE_FONT_FAMILY.to_string()),
                    foreground_color: (range.formatting.code == Some(true))
                        .then(|| CODE_TEXT_HEX.to_string()),
                    background_color: (range.formatting.code == Some(true))
                        .then(|| CODE_BACKGROUND_HEX.to_string()),
                    ..Default::default()
                };
                if let Some(built) = build_update_text_style_request(
                    range.start_index,
                    range.end_index,
                    &style,
                    self.tab_id,
                )? {
                    self.format_requests.push(built.request);
                }
            }
            if let Some(ref link) = range.formatting.link {
                let style = TextStyleArgs {
                    link_url: Some(link.clone()),
                    ..Default::default()
                };
                if let Some(built) = build_update_text_style_request(
                    range.start_index,
                    range.end_index,
                    &style,
                    self.tab_id,
                )? {
                    self.format_requests.push(built.request);
                }
            }
        }

        // 2. Headings
        for para in &self.paragraph_ranges {
            let style = ParagraphStyleArgs {
                named_style_type: Some(para.named_style_type.clone()),
                ..Default::default()
            };
            if let Some(built) = build_update_paragraph_style_request(
                para.start_index,
                para.end_index,
                &style,
                self.tab_id,
            ) {
                self.format_requests.push(built.request);
            }
        }

        // 3. Normal paragraph spacing (spaceBelow: 8pt)
        for &(start, end) in &self.normal_paragraph_ranges {
            let mut range = json!({ "startIndex": start, "endIndex": end });
            if let Some(tid) = self.tab_id {
                range["tabId"] = json!(tid);
            }
            self.format_requests.push(json!({
                "updateParagraphStyle": {
                    "range": range,
                    "paragraphStyle": {
                        "spaceBelow": { "magnitude": 8, "unit": "PT" }
                    },
                    "fields": "spaceBelow"
                }
            }));
        }

        // 4. List trailing spacing
        for &(start, end) in &self.list_spacing_ranges {
            let mut range = json!({ "startIndex": start, "endIndex": end });
            if let Some(tid) = self.tab_id {
                range["tabId"] = json!(tid);
            }
            self.format_requests.push(json!({
                "updateParagraphStyle": {
                    "range": range,
                    "paragraphStyle": {
                        "spaceBelow": { "magnitude": 8, "unit": "PT" }
                    },
                    "fields": "spaceBelow"
                }
            }));
        }

        // 5. Code block 1x1 table styling
        for cb in &self.code_block_ranges {
            let mut table_loc = json!({ "index": cb.table_start_index + 1 });
            if let Some(tid) = self.tab_id {
                table_loc["tabId"] = json!(tid);
            }

            if cb.text_end_index > cb.text_start_index {
                let style = TextStyleArgs {
                    font_family: Some(CODE_FONT_FAMILY.to_string()),
                    ..Default::default()
                };
                if let Some(built) = build_update_text_style_request(
                    cb.text_start_index,
                    cb.text_end_index,
                    &style,
                    self.tab_id,
                )? {
                    self.format_requests.push(built.request);
                }
            }

            let border = json!({
                "color": { "color": { "rgbColor": {
                    "red": CODE_BLOCK_BORDER_R,
                    "green": CODE_BLOCK_BORDER_G,
                    "blue": CODE_BLOCK_BORDER_B
                }}},
                "width": { "magnitude": 0.5, "unit": "PT" },
                "dashStyle": "SOLID"
            });

            self.format_requests.push(json!({
                "updateTableCellStyle": {
                    "tableRange": {
                        "tableCellLocation": {
                            "tableStartLocation": table_loc,
                            "rowIndex": 0,
                            "columnIndex": 0
                        },
                        "rowSpan": 1,
                        "columnSpan": 1
                    },
                    "tableCellStyle": {
                        "backgroundColor": { "color": { "rgbColor": {
                            "red": CODE_BLOCK_BG_R,
                            "green": CODE_BLOCK_BG_G,
                            "blue": CODE_BLOCK_BG_B
                        }}},
                        "paddingTop": { "magnitude": 8, "unit": "PT" },
                        "paddingBottom": { "magnitude": 8, "unit": "PT" },
                        "paddingLeft": { "magnitude": 12, "unit": "PT" },
                        "paddingRight": { "magnitude": 12, "unit": "PT" },
                        "borderTop": border,
                        "borderBottom": border,
                        "borderLeft": border,
                        "borderRight": border
                    },
                    "fields": "backgroundColor,paddingTop,paddingBottom,paddingLeft,paddingRight,borderTop,borderBottom,borderLeft,borderRight"
                }
            }));
        }

        // 6. Horizontal rules
        for &(start, end) in &self.hr_ranges {
            let mut range = json!({ "startIndex": start, "endIndex": end });
            if let Some(tid) = self.tab_id {
                range["tabId"] = json!(tid);
            }
            self.format_requests.push(json!({
                "updateParagraphStyle": {
                    "range": range,
                    "paragraphStyle": {
                        "borderBottom": {
                            "color": { "color": { "rgbColor": { "red": 0.75, "green": 0.75, "blue": 0.75 } } },
                            "width": { "magnitude": 1, "unit": "PT" },
                            "padding": { "magnitude": 6, "unit": "PT" },
                            "dashStyle": "SOLID"
                        }
                    },
                    "fields": "borderBottom"
                }
            }));
        }

        // 7. List bullets — merge adjacent items of same preset, apply bottom-to-top
        let mut valid_items: Vec<(i64, i64, &'static str)> = self
            .pending_list_items
            .iter()
            .filter_map(|item| {
                let end = item.end_index?;
                (end > item.start_index).then_some((item.start_index, end, item.bullet_preset))
            })
            .collect();
        valid_items.sort_by_key(|(s, _, _)| *s);

        let mut merged: Vec<(i64, i64, &'static str)> = Vec::new();
        for (start, end, preset) in valid_items {
            if let Some(last) = merged.last_mut()
                && last.2 == preset
                && start <= last.1 + 1
            {
                last.1 = last.1.max(end);
            } else {
                merged.push((start, end, preset));
            }
        }

        merged.sort_by_key(|item| std::cmp::Reverse(item.0));
        for (start, end, preset) in merged {
            let mut range = json!({ "startIndex": start, "endIndex": end });
            if let Some(tid) = self.tab_id {
                range["tabId"] = json!(tid);
            }
            self.format_requests.push(json!({
                "createParagraphBullets": {
                    "range": range,
                    "bulletPreset": preset
                }
            }));
        }

        Ok(())
    }
}

fn strip_task_prefix(text: &str) -> Option<&str> {
    let rest = text
        .strip_prefix("[ ] ")
        .or_else(|| text.strip_prefix("[x] "))
        .or_else(|| text.strip_prefix("[X] "))?;
    Some(rest)
}

fn heading_level_num(level: HeadingLevel) -> usize {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

pub fn convert_markdown_to_requests(
    markdown: &str,
    start_index: i64,
    tab_id: Option<&str>,
    options: ConversionOptions,
) -> ToolResult<Vec<Value>> {
    if markdown.trim().is_empty() {
        return Ok(Vec::new());
    }

    let mut parser_opts = Options::empty();
    parser_opts.insert(Options::ENABLE_TABLES);
    parser_opts.insert(Options::ENABLE_STRIKETHROUGH);
    parser_opts.insert(Options::ENABLE_TASKLISTS);

    let parser = Parser::new_ext(markdown, parser_opts);

    let mut ctx = ConversionContext {
        current_index: start_index,
        insert_requests: Vec::new(),
        format_requests: Vec::new(),
        text_ranges: Vec::new(),
        formatting_stack: Vec::new(),
        list_stack: Vec::new(),
        paragraph_ranges: Vec::new(),
        normal_paragraph_ranges: Vec::new(),
        list_spacing_ranges: Vec::new(),
        pending_list_items: Vec::new(),
        open_list_item_stack: Vec::new(),
        hr_ranges: Vec::new(),
        code_block_ranges: Vec::new(),
        table_state: None,
        in_table_cell: false,
        in_code_block: false,
        code_block_buf: String::new(),
        html_block_buf: String::new(),
        tab_id,
        current_paragraph_start: None,
        current_heading_level: None,
        title_consumed: false,
        first_heading_as_title: options.first_heading_as_title,
    };

    for event in parser {
        if matches!(
            event,
            Event::Rule
                | Event::Start(
                    Tag::Paragraph
                        | Tag::Heading { .. }
                        | Tag::BlockQuote(_)
                        | Tag::CodeBlock(_)
                        | Tag::HtmlBlock
                        | Tag::List(_)
                        | Tag::Table(_)
                )
        ) {
            ctx.close_tight_item_text();
        }

        match event {
            Event::Start(tag) => match tag {
                Tag::Heading { level, .. } => {
                    ctx.current_heading_level = Some(heading_level_num(level));
                    ctx.current_paragraph_start = Some(ctx.current_index);
                }
                Tag::Paragraph => {
                    if ctx.list_stack.is_empty() {
                        ctx.current_paragraph_start = Some(ctx.current_index);
                    }
                }
                Tag::Strong => ctx.formatting_stack.push(FormattingState {
                    bold: Some(true),
                    ..Default::default()
                }),
                Tag::Emphasis => ctx.formatting_stack.push(FormattingState {
                    italic: Some(true),
                    ..Default::default()
                }),
                Tag::Strikethrough => ctx.formatting_stack.push(FormattingState {
                    strikethrough: Some(true),
                    ..Default::default()
                }),
                Tag::Link { dest_url, .. } => {
                    let href = dest_url.to_string();
                    if !href.is_empty() {
                        ctx.formatting_stack.push(FormattingState {
                            link: Some(href),
                            ..Default::default()
                        });
                    }
                }
                Tag::List(first_num) => {
                    let kind = if first_num.is_some() {
                        ListKind::Ordered
                    } else {
                        ListKind::Bullet
                    };
                    let level = ctx.list_stack.len();
                    ctx.list_stack.push(ListState { kind, level });
                }
                Tag::Item => {
                    if let Some(current_list) = ctx.list_stack.last() {
                        let item_start = ctx.current_index;
                        let level = current_list.level;
                        let preset = match current_list.kind {
                            ListKind::Ordered => "NUMBERED_DECIMAL_ALPHA_ROMAN",
                            ListKind::Bullet => "BULLET_DISC_CIRCLE_SQUARE",
                        };
                        if level > 0 {
                            ctx.insert_text(&"\t".repeat(level));
                        }
                        ctx.pending_list_items.push(PendingListItem {
                            start_index: item_start,
                            end_index: None,
                            bullet_preset: preset,
                            task_prefix_processed: false,
                            content_start: ctx.current_index,
                        });
                        let idx = ctx.pending_list_items.len() - 1;
                        ctx.open_list_item_stack.push(idx);
                    }
                }
                Tag::CodeBlock(CodeBlockKind::Fenced(_))
                | Tag::CodeBlock(CodeBlockKind::Indented) => {
                    ctx.in_code_block = true;
                    ctx.code_block_buf.clear();
                }
                Tag::Table(_) => {
                    ctx.table_state = Some(TableState {
                        rows: Vec::new(),
                        current_row: Vec::new(),
                        in_header: false,
                        current_cell: None,
                    });
                }
                Tag::TableHead => {
                    if let Some(ref mut ts) = ctx.table_state {
                        ts.in_header = true;
                        ts.current_row.clear();
                    }
                }
                Tag::TableRow => {
                    if let Some(ref mut ts) = ctx.table_state {
                        ts.current_row.clear();
                    }
                }
                Tag::TableCell => {
                    if let Some(ref mut ts) = ctx.table_state {
                        ts.current_cell = Some(TableCellData {
                            text: String::new(),
                            utf16_len: 0,
                            is_header: ts.in_header,
                            text_ranges: Vec::new(),
                        });
                        ctx.in_table_cell = true;
                    }
                }
                _ => {}
            },
            Event::End(tag_end) => match tag_end {
                TagEnd::Heading(_) => {
                    if let (Some(level), Some(pstart)) =
                        (ctx.current_heading_level, ctx.current_paragraph_start)
                    {
                        let use_title =
                            ctx.first_heading_as_title && !ctx.title_consumed && level == 1;
                        if use_title {
                            ctx.title_consumed = true;
                        }
                        ctx.paragraph_ranges.push(ParagraphRange {
                            start_index: pstart,
                            end_index: ctx.current_index,
                            named_style_type: if use_title {
                                "TITLE".to_string()
                            } else {
                                format!("HEADING_{level}")
                            },
                        });
                        ctx.insert_text("\n");
                    }
                    ctx.current_heading_level = None;
                    ctx.current_paragraph_start = None;
                }
                TagEnd::Paragraph => ctx.close_paragraph(),
                TagEnd::HtmlBlock => ctx.flush_html_block(),
                TagEnd::Strong => ctx.pop_formatting(|s| s.bold.is_some()),
                TagEnd::Emphasis => ctx.pop_formatting(|s| s.italic.is_some()),
                TagEnd::Strikethrough => ctx.pop_formatting(|s| s.strikethrough.is_some()),
                TagEnd::Link => ctx.pop_formatting(|s| s.link.is_some()),
                TagEnd::Item => {
                    ctx.close_tight_item_text();
                    if let Some(open_idx) = ctx.open_list_item_stack.pop() {
                        if ctx.pending_list_items[open_idx].end_index.is_none() {
                            let end_idx = if ctx.last_insert_ends_with_newline() {
                                ctx.current_index - 1
                            } else {
                                ctx.current_index
                            };
                            if end_idx > ctx.pending_list_items[open_idx].start_index {
                                ctx.pending_list_items[open_idx].end_index = Some(end_idx);
                            }
                        }
                        if !ctx.last_insert_ends_with_newline() {
                            ctx.insert_text("\n");
                        }
                    }
                }
                TagEnd::List(_) => {
                    ctx.list_stack.pop();
                    if ctx.list_stack.is_empty() {
                        for item in ctx.pending_list_items.iter().rev() {
                            if let Some(end) = item.end_index
                                && end > item.start_index
                            {
                                ctx.list_spacing_ranges.push((item.start_index, end));
                                break;
                            }
                        }
                    }
                }
                TagEnd::CodeBlock => {
                    ctx.in_code_block = false;
                    ctx.flush_code_block();
                }
                TagEnd::TableCell => {
                    if let Some(ref mut ts) = ctx.table_state
                        && let Some(cell) = ts.current_cell.take()
                    {
                        ts.current_row.push(cell);
                    }
                    ctx.in_table_cell = false;
                }
                TagEnd::TableHead => {
                    if let Some(ref mut ts) = ctx.table_state {
                        if !ts.current_row.is_empty() {
                            let row = std::mem::take(&mut ts.current_row);
                            ts.rows.push(row);
                        }
                        ts.in_header = false;
                    }
                }
                TagEnd::TableRow => {
                    if let Some(ref mut ts) = ctx.table_state
                        && !ts.current_row.is_empty()
                    {
                        let row = std::mem::take(&mut ts.current_row);
                        ts.rows.push(row);
                    }
                }
                TagEnd::Table => {
                    if let Some(ts) = ctx.table_state.take() {
                        ctx.in_table_cell = false;
                        ctx.flush_table(ts)?;
                    }
                }
                _ => {}
            },
            Event::Text(text) => ctx.emit_text(&text),
            Event::Html(html) => ctx.html_block_buf.push_str(&html),
            Event::InlineHtml(html) => ctx.emit_text(&html),
            Event::Code(code) => {
                ctx.formatting_stack.push(FormattingState {
                    code: Some(true),
                    ..Default::default()
                });
                ctx.emit_text(&code);
                ctx.pop_formatting(|s| s.code.is_some());
            }
            Event::TaskListMarker(_checked) => {
                if let Some(&open_idx) = ctx.open_list_item_stack.last() {
                    ctx.pending_list_items[open_idx].task_prefix_processed = true;
                    ctx.pending_list_items[open_idx].bullet_preset = "BULLET_CHECKBOX";
                }
            }
            Event::SoftBreak => {
                if ctx.in_table_cell
                    && let Some(ref mut ts) = ctx.table_state
                    && let Some(ref mut cell) = ts.current_cell
                {
                    cell.text.push(' ');
                    cell.utf16_len += 1;
                } else {
                    ctx.insert_text(" ");
                }
            }
            Event::HardBreak => {
                if ctx.in_table_cell
                    && let Some(ref mut ts) = ctx.table_state
                    && let Some(ref mut cell) = ts.current_cell
                {
                    cell.text.push('\n');
                    cell.utf16_len += 1;
                } else {
                    ctx.insert_text("\n");
                }
            }
            Event::Rule => {
                if !ctx.insert_requests.is_empty() && !ctx.last_insert_ends_with_newline() {
                    ctx.insert_text("\n");
                }
                let start = ctx.current_index;
                ctx.insert_text("\n");
                ctx.hr_ranges.push((start, ctx.current_index));
            }
            _ => {}
        }
    }

    ctx.finalize_formatting()?;
    let mut out = ctx.insert_requests;
    out.extend(ctx.format_requests);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_heading_paragraph_and_bold() {
        let reqs = convert_markdown_to_requests(
            "# Title\n\nHello **world**!\n",
            1,
            None,
            ConversionOptions {
                first_heading_as_title: true,
            },
        )
        .unwrap();
        assert!(reqs.iter().any(|r| {
            r.get("updateParagraphStyle")
                .and_then(|u| u.get("paragraphStyle"))
                .and_then(|p| p.get("namedStyleType"))
                .and_then(|v| v.as_str())
                == Some("TITLE")
        }));
        assert!(reqs.iter().any(|r| {
            r.get("updateTextStyle")
                .and_then(|u| u.get("textStyle"))
                .and_then(|t| t.get("bold"))
                .and_then(|v| v.as_bool())
                == Some(true)
        }));
    }

    #[test]
    fn converts_table_and_code_block() {
        let md = "| A | B |\n| --- | --- |\n| 1 | 2 |\n\n```rust\nfn main() {}\n```\n";
        let reqs = convert_markdown_to_requests(md, 1, None, ConversionOptions::default()).unwrap();
        let insert_tables: Vec<_> = reqs
            .iter()
            .filter(|r| r.get("insertTable").is_some())
            .collect();
        assert_eq!(insert_tables.len(), 2);
        assert_eq!(insert_tables[0]["insertTable"]["rows"], 2);
        assert_eq!(insert_tables[0]["insertTable"]["columns"], 2);
        assert_eq!(insert_tables[1]["insertTable"]["rows"], 1);
        assert_eq!(insert_tables[1]["insertTable"]["columns"], 1);
    }

    #[test]
    fn converts_task_list_to_checkbox_bullets() {
        let md = "- [ ] Todo 1\n- [x] Todo 2\n";
        let reqs = convert_markdown_to_requests(md, 1, None, ConversionOptions::default()).unwrap();
        assert!(reqs.iter().any(|r| {
            r.get("createParagraphBullets")
                .and_then(|b| b.get("bulletPreset"))
                .and_then(|v| v.as_str())
                == Some("BULLET_CHECKBOX")
        }));
    }

    /// Applies the `insertText` requests in order, as the Docs API would.
    fn inserted_text(reqs: &[Value]) -> String {
        let mut units: Vec<u16> = Vec::new();
        for it in reqs.iter().filter_map(|r| r.get("insertText")) {
            let at = it["location"]["index"].as_i64().unwrap() as usize - 1;
            units.splice(at..at, it["text"].as_str().unwrap().encode_utf16());
        }
        String::from_utf16(&units).unwrap()
    }

    fn convert(md: &str) -> Vec<Value> {
        convert_markdown_to_requests(md, 1, None, ConversionOptions::default()).unwrap()
    }

    /// `(text covered, preset)` for every bullet range, in document order.
    fn bullets(reqs: &[Value]) -> Vec<(String, String)> {
        let units: Vec<u16> = inserted_text(reqs).encode_utf16().collect();
        let mut out: Vec<(usize, String, String)> = reqs
            .iter()
            .filter_map(|r| r.get("createParagraphBullets"))
            .map(|b| {
                let start = b["range"]["startIndex"].as_i64().unwrap() as usize - 1;
                let end = b["range"]["endIndex"].as_i64().unwrap() as usize - 1;
                (
                    start,
                    String::from_utf16(&units[start..end]).unwrap(),
                    b["bulletPreset"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        out.sort();
        out.into_iter().map(|(_, t, p)| (t, p)).collect()
    }

    #[test]
    fn nested_tight_list_items_get_their_own_paragraph() {
        let reqs = convert("- a\n- b\n  - c\n    - d\n- e");
        assert_eq!(inserted_text(&reqs), "a\nb\n\tc\n\t\td\ne\n");
        assert_eq!(
            bullets(&reqs),
            vec![(
                "a\nb\n\tc\n\t\td\ne".to_string(),
                "BULLET_DISC_CIRCLE_SQUARE".to_string()
            )]
        );
    }

    #[test]
    fn nested_list_keeps_parent_and_child_presets_apart() {
        let reqs = convert("1. a\n2. b\n   - c\n3. d");
        assert_eq!(inserted_text(&reqs), "a\nb\n\tc\nd\n");
        assert_eq!(
            bullets(&reqs),
            vec![
                ("a\nb".into(), "NUMBERED_DECIMAL_ALPHA_ROMAN".into()),
                ("\tc".into(), "BULLET_DISC_CIRCLE_SQUARE".into()),
                ("d".into(), "NUMBERED_DECIMAL_ALPHA_ROMAN".into()),
            ]
        );
    }

    #[test]
    fn blocks_inside_tight_items_start_on_a_new_line() {
        assert_eq!(inserted_text(&convert("- a\n  > q\n- b")), "a\nq\nb\n");
        assert_eq!(inserted_text(&convert("- a\n  # h\n- b")), "a\nh\nb\n");
    }

    #[test]
    fn code_block_in_tight_item_is_not_part_of_the_bullet() {
        let reqs = convert("- a\n  ```\n  x\n  ```\n- b");
        let b = &reqs
            .iter()
            .filter_map(|r| r.get("createParagraphBullets"))
            .next_back()
            .unwrap()["range"];
        assert_eq!((&b["startIndex"], &b["endIndex"]), (&json!(1), &json!(2)));
    }

    #[test]
    fn html_is_kept_as_literal_text() {
        for (md, expected) in [
            ("<div>block</div>\n\npara", "<div>block</div>\npara\n"),
            ("<b>html</b> in <br> x", "<b>html</b> in <br> x\n"),
            ("<div>\n  one\n</div>", "<div> one </div>\n"),
            ("<div>\r\none\r\n</div>\r\n", "<div> one </div>\n"),
            ("<!-- note -->\n\nx", "<!-- note -->\nx\n"),
            ("<pre>\na\n\nb\n</pre>", "<pre> a\nb </pre>\n"),
            ("- a\n  <div>x</div>\n- b", "a\n<div>x</div>\nb\n"),
        ] {
            assert_eq!(inserted_text(&convert(md)), expected, "input: {md:?}");
        }
    }

    #[test]
    fn html_in_table_cells_is_kept() {
        let reqs = convert("| a |\n|---|\n| x<br>y |");
        let cell: String = reqs
            .iter()
            .filter_map(|r| r["insertText"]["text"].as_str())
            .collect();
        assert!(cell.contains("x<br>y"), "{cell:?}");
    }
}
