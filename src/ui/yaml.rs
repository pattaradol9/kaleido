//! The YAML editor behind the Edit and Create tabs. It completes field names and enum values from
//! the cluster's own schemas, indents the next line on Enter, and says what the completion list
//! would replace. The formatting itself is in [`crate::k8s::util::format_yaml`].

use super::{margin, space};
use std::sync::Arc;

use eframe::egui::{
    self, Align2, Color32, CursorIcon, FontId, Galley, Key, Margin, Modifiers, Rect, Sense, Stroke, TextBuffer,
    text::{CCursor, CCursorRange, LayoutJob, TextFormat},
};
use serde_json::Value;

use super::radius;
use crate::k8s::conn::Connection;
use crate::k8s::schema::{self, Seg};
use crate::task::Task;
use crate::theme::Palette;

/// Width of the line-number gutter, left of the text.
const GUTTER: f32 = 44.0;
/// Rows the completion list shows at once.
const ROWS: usize = 8;
const ROW_HEIGHT: f32 = 22.0;

/// One suggestion: the label and type shown in the list, and the text that replaces the prefix.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub label: String,
    pub detail: String,
    pub insert: String,
}

/// The suggestions for a caret position. `start` is the char index where the typed prefix begins.
#[derive(Clone, Debug, PartialEq)]
pub struct Completion {
    pub items: Vec<Item>,
    pub start: usize,
    /// Nothing has been typed yet, so the list only shows when asked for.
    pub empty: bool,
}

pub struct Editor {
    /// Unique per editor. egui keeps a text edit's cursor and undo history under its id, and the
    /// dock draws every Edit and Create tab in the same place: with a shared id, Ctrl+Z in one tab
    /// would bring back another tab's text, which Save would then send to the cluster.
    id: egui::Id,
    /// A schema fetch in flight, with the apiVersion it is for.
    fetching: Option<(String, Task<Arc<Value>>)>,
    open: Option<Open>,
    /// Opened with Ctrl+Space, so it stays open before anything is typed.
    manual: bool,
    /// The caret and length where Escape closed the list. It stays closed until the text moves.
    dismissed: Option<(usize, usize)>,
    /// The least height the text area takes, so a short document still fills its container.
    min_height: f32,
}

impl Default for Editor {
    fn default() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Self {
            id: egui::Id::unique(("yaml-editor", n)),
            fetching: None,
            open: None,
            manual: false,
            dismissed: None,
            min_height: 0.0,
        }
    }
}

struct Open {
    completion: Completion,
    caret: usize,
    selected: usize,
}

impl Editor {
    /// Makes the text area at least `height` tall, so it fills the box it is in.
    pub fn set_min_height(&mut self, height: f32) {
        self.min_height = height;
    }

    /// Draws the editor over `text`, with line numbers in every case. The schema for its apiVersion
    /// is fetched on first use. When `editable` is false the text is shown read-only: it can still
    /// be selected and copied, but no key or completion changes it.
    pub fn show(&mut self, ui: &mut egui::Ui, text: &mut String, conn: &Connection, editable: bool, p: &Palette) {
        let ctx = ui.ctx().clone();
        let id = self.id;
        self.poll_schema(&ctx, text, conn);

        let focused = editable && ui.memory(|m| m.has_focus(id));
        let caret = egui::TextEdit::load_state(&ctx, id)
            .and_then(|s| s.cursor.char_range())
            .map(|r| r.primary.index.0);
        if focused {
            self.take_keys(ui, text, id, caret, &conn.schemas);
        }

        let mut layout = |ui: &egui::Ui, buf: &dyn TextBuffer, wrap: f32| highlighted(ui, buf.as_str(), wrap, p);
        let output = egui::TextEdit::multiline(text)
            .id(id)
            .code_editor()
            .interactive(editable)
            .margin(Margin {
                left: GUTTER as i8,
                right: 6,
                top: 4,
                bottom: 4,
            })
            .layouter(&mut layout)
            .desired_width(f32::INFINITY)
            .desired_rows(20)
            .min_size(egui::vec2(0.0, self.min_height))
            .show(ui);
        let focused = editable && output.response.has_focus();
        let caret = output.cursor_range.map(|r| r.primary.index.0);
        if !focused {
            self.manual = false;
        }
        let caret_rect = caret
            .filter(|_| focused)
            .map(|c| output.galley.pos_from_cursor(CCursor::new(c)));
        paint_lines(ui, &output, caret_rect, p);
        self.refresh(text, caret.filter(|_| focused), &conn.schemas);

        let mut picked = None;
        if let (Some(open), Some(caret)) = (&self.open, caret) {
            let at = output.galley.pos_from_cursor(CCursor::new(caret)).left_bottom();
            let pos = output.galley_pos + at.to_vec2() + egui::vec2(0.0, 4.0);
            egui::Area::new(id.with("completions"))
                .order(egui::Order::Foreground)
                .fixed_pos(pos)
                .show(&ctx, |ui| {
                    egui::Frame::new()
                        .fill(p.panel)
                        .stroke(Stroke::new(1.0, p.border))
                        .corner_radius(radius::M)
                        .inner_margin(margin(space::XS))
                        .shadow(egui::Shadow {
                            offset: [0, 6],
                            blur: 18,
                            spread: 0,
                            color: egui::Color32::from_black_alpha(90),
                        })
                        .show(ui, |ui| {
                            ui.set_width(280.0);
                            let items = &open.completion.items;
                            let first = open.selected.saturating_sub(ROWS - 1);
                            for (i, item) in items.iter().enumerate().skip(first).take(ROWS) {
                                if row(ui, item, i == open.selected, p).clicked() {
                                    picked = Some(i);
                                }
                            }
                        });
                });
        }
        if let (Some(index), Some(open)) = (picked, &self.open) {
            let item = open.completion.items[index].clone();
            let start = open.completion.start;
            self.accept(&ctx, id, text, &item, start, open.caret);
        }
    }

    /// Fetches the schema for the document's apiVersion, unless it is cached.
    fn poll_schema(&mut self, ctx: &egui::Context, text: &str, conn: &Connection) {
        if let Some(result) = self.fetching.as_ref().and_then(|(_, task)| task.take())
            && let Some((api, _)) = self.fetching.take()
        {
            conn.schemas.remember(&api, result.ok());
        }
        if self.fetching.is_none()
            && !conn.is_offline()
            && let Some(api) = top_value(text, "apiVersion")
            && conn.schemas.cached(&api).is_none()
        {
            let fetch = schema::fetch(conn.client.clone(), api.clone());
            self.fetching = Some((api, Task::spawn(ctx, fetch)));
        }
    }

    /// Takes the keys the completion list and the indent rule need before the text edit sees them.
    fn take_keys(
        &mut self,
        ui: &mut egui::Ui,
        text: &mut String,
        id: egui::Id,
        caret: Option<usize>,
        schemas: &schema::Cache,
    ) {
        let ctx = ui.ctx().clone();
        if ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Space)) {
            self.manual = true;
            self.dismissed = None;
            self.refresh(text, caret, schemas);
        }

        let mut accept = None;
        if let Some(open) = &mut self.open {
            let n = open.completion.items.len();
            if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowDown)) {
                open.selected = (open.selected + 1) % n;
            }
            if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowUp)) {
                open.selected = (open.selected + n - 1) % n;
            }
            if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                accept = Some(None);
            } else if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Tab))
                || ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter))
            {
                accept = Some(Some(open.selected));
            }
        }
        match accept {
            Some(Some(index)) => {
                if let Some(open) = self.open.take() {
                    let item = open.completion.items[index].clone();
                    self.accept(&ctx, id, text, &item, open.completion.start, open.caret);
                }
            }
            Some(None) => {
                self.open = None;
                self.manual = false;
                self.dismissed = caret.map(|c| (c, text.len()));
            }
            None => edit_keys(ui, text, id),
        }
    }

    /// Recomputes the list for the caret after this frame's edits. `caret` is `None` when the
    /// editor has no focus.
    fn refresh(&mut self, text: &str, caret: Option<usize>, schemas: &schema::Cache) {
        let selected = self.open.as_ref().map_or(0, |o| o.selected);
        self.open = None;
        let Some(caret) = caret else { return };
        if self.dismissed == Some((caret, text.len())) {
            return;
        }
        let Some(completion) = complete(text, caret, schemas) else {
            return;
        };
        if completion.items.is_empty() || (completion.empty && !self.manual) {
            return;
        }
        let selected = selected.min(completion.items.len() - 1);
        self.open = Some(Open {
            completion,
            caret,
            selected,
        });
    }

    fn accept(
        &mut self,
        ctx: &egui::Context,
        id: egui::Id,
        text: &mut String,
        item: &Item,
        start: usize,
        caret: usize,
    ) {
        replace(text, start, caret, &item.insert);
        set_selection(
            ctx,
            id,
            start + item.insert.chars().count(),
            start + item.insert.chars().count(),
        );
        ctx.memory_mut(|m| m.request_focus(id));
        self.open = None;
        self.manual = false;
        self.dismissed = None;
    }
}

/// One row of the list: the field name in monospace, its type on the right.
fn row(ui: &mut egui::Ui, item: &Item, selected: bool, p: &Palette) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), ROW_HEIGHT), Sense::click());
    let response = response.on_hover_cursor(CursorIcon::PointingHand);
    let painter = ui.painter();
    if selected {
        painter.rect_filled(rect, radius::S, p.tint(p.accent, p.panel, 0.25));
    } else if response.hovered() {
        painter.rect_filled(rect, radius::S, p.hover());
    }
    painter.text(
        rect.left_center() + egui::vec2(8.0, 0.0),
        Align2::LEFT_CENTER,
        &item.label,
        FontId::monospace(12.5),
        p.text,
    );
    painter.text(
        rect.right_center() - egui::vec2(8.0, 0.0),
        Align2::RIGHT_CENTER,
        &item.detail,
        FontId::proportional(super::text::S),
        p.muted,
    );
    response
}

/// The suggestions for the caret in `text`, from the schema of the document's kind. `None` when
/// the schema is not loaded or the caret is not where a field name or value goes.
pub fn complete(text: &str, caret: usize, schemas: &schema::Cache) -> Option<Completion> {
    let api = top_value(text, "apiVersion")?;
    let kind = top_value(text, "kind")?;
    let doc = schemas.cached(&api)??;
    let root = schema::kind_schema(&doc, &api, &kind)?;
    let spot = spot(text, caret)?;
    if spot.on_value {
        let field = schema::at(&doc, root, &spot.path)?;
        let items = schema::enum_values(&doc, field)
            .into_iter()
            .filter(|v| matches(v, &spot.prefix))
            .map(|v| Item {
                detail: "value".into(),
                insert: v.clone(),
                label: v,
            })
            .collect();
        Some(Completion {
            items,
            start: spot.start,
            empty: spot.prefix.is_empty(),
        })
    } else {
        let map = schema::at(&doc, root, &spot.path)?;
        let items = schema::fields(&doc, map)
            .into_iter()
            .filter(|(name, _)| matches(name, &spot.prefix))
            .map(|(name, ty)| Item {
                insert: key_insert(&name, &ty),
                label: name,
                detail: ty,
            })
            .collect();
        Some(Completion {
            items,
            start: spot.start,
            empty: spot.prefix.is_empty(),
        })
    }
}

/// Where the caret is in the document: the path of fields above it, and what is typed so far.
#[derive(Debug, PartialEq)]
struct Spot {
    path: Vec<Seg>,
    prefix: String,
    start: usize,
    /// True when the caret is after `key: `, so the value is completed rather than a key.
    on_value: bool,
}

fn spot(text: &str, caret: usize) -> Option<Spot> {
    let before: String = text.chars().take(caret).collect();
    let mut lines: Vec<&str> = before.split('\n').collect();
    let line = lines.pop()?;
    let (dashes, col, content) = split(line);
    let mut path = enclosing(&lines, dashes.first().copied().unwrap_or(col));
    path.extend(dashes.iter().map(|_| Seg::Item));

    let (prefix, on_value) = match colon(content) {
        Some((key, after)) => {
            // A value is completed only once a space follows the colon.
            if !after.starts_with(' ') {
                return None;
            }
            path.push(Seg::Field(key.to_string()));
            (after.trim_start().to_string(), true)
        }
        None => {
            let valid = content.chars().all(|c| c.is_ascii_alphanumeric() || "-._/".contains(c));
            if !valid {
                return None;
            }
            (content.to_string(), false)
        }
    };
    let start = caret - prefix.chars().count();
    Some(Spot {
        path,
        prefix,
        start,
        on_value,
    })
}

/// The fields and list items that enclose a line whose content starts at `column`, outermost
/// first. Only lines above the caret are read; a sibling at the same column is not an ancestor.
fn enclosing(lines: &[&str], column: usize) -> Vec<Seg> {
    let mut out = Vec::new();
    let mut cur = column;
    for line in lines.iter().rev() {
        if cur == 0 {
            break;
        }
        let (dashes, col, content) = split(line);
        if dashes.is_empty() && (content.is_empty() || content.starts_with('#')) {
            continue;
        }
        // A `key:` with nothing after it opens a block. In `- key:` the key sits inside the item.
        if let Some((key, after)) = colon(content)
            && (after.trim().is_empty() || after.trim().starts_with('#'))
            && col < cur
        {
            out.push(Seg::Field(key.to_string()));
            cur = col;
        }
        for dash in dashes.iter().rev() {
            if *dash < cur {
                out.push(Seg::Item);
                cur = *dash;
            }
        }
    }
    out.reverse();
    out
}

/// Splits a line into the columns of its `- ` markers, the column where its content starts, and
/// the content itself.
fn split(line: &str) -> (Vec<usize>, usize, &str) {
    let mut rest = line;
    let mut col = 0;
    let mut dashes = Vec::new();
    loop {
        let trimmed = rest.trim_start_matches(' ');
        col += rest.len() - trimmed.len();
        rest = trimmed;
        if rest == "-" || rest.starts_with("- ") {
            dashes.push(col);
            col += 1;
            rest = &rest[1..];
        } else {
            return (dashes, col, rest);
        }
    }
}

/// `key` and what follows its colon, when the content is a `key:` line. A colon with no space
/// after it, as in a URL, is not a key.
fn colon(content: &str) -> Option<(&str, &str)> {
    let idx = content.find(':')?;
    let after = &content[idx + 1..];
    if !(after.is_empty() || after.starts_with(' ')) {
        return None;
    }
    let key = content[..idx].trim();
    (!key.is_empty() && !key.contains(' ')).then_some((key, after))
}

/// The text Enter inserts at `caret`: a newline indented to the current key, and two spaces
/// deeper after a line that opens a block.
pub fn newline_indent(text: &str, caret: usize) -> String {
    let before: String = text.chars().take(caret).collect();
    let line = before.rsplit('\n').next().unwrap_or("");
    let (_, col, content) = split(line);
    let deeper = if content.trim_end().ends_with(':') { 2 } else { 0 };
    format!("\n{}", " ".repeat(col + deeper))
}

/// The top-level `key: value` in a manifest, read from its lines.
fn top_value(text: &str, key: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let rest = line.strip_prefix(key)?.strip_prefix(':')?;
        Some(rest.trim().trim_matches(|c| c == '"' || c == '\'').to_string())
    })
}

/// A field that takes a plain value gets a space after its colon; a block gets none.
fn key_insert(name: &str, ty: &str) -> String {
    if matches!(ty, "string" | "integer" | "number" | "boolean") {
        format!("{name}: ")
    } else {
        format!("{name}:")
    }
}

fn matches(candidate: &str, prefix: &str) -> bool {
    candidate.to_lowercase().starts_with(&prefix.to_lowercase())
}

/// Replaces the chars `start..end` of `text` with `with`.
fn replace(text: &mut String, start: usize, end: usize, with: &str) {
    let from = byte_at(text, start);
    let to = byte_at(text, end);
    text.replace_range(from..to, with);
}

fn byte_at(text: &str, chars: usize) -> usize {
    text.char_indices().nth(chars).map_or(text.len(), |(i, _)| i)
}

/// Sets the selection, which egui keeps in the editor's own state. Equal ends move the caret.
fn set_selection(ctx: &egui::Context, id: egui::Id, from: usize, to: usize) {
    let mut state = egui::TextEdit::load_state(ctx, id).unwrap_or_default();
    state
        .cursor
        .set_char_range(Some(CCursorRange::two(CCursor::new(from), CCursor::new(to))));
    state.store(ctx, id);
}

/// The selected chars as `(start, end)`, with the caret as an empty range.
fn selection(ctx: &egui::Context, id: egui::Id) -> Option<(usize, usize)> {
    let range = egui::TextEdit::load_state(ctx, id)?.cursor.char_range()?;
    let (a, b) = (range.primary.index.0, range.secondary.index.0);
    Some((a.min(b), a.max(b)))
}

/// The keys that edit text, taken before the text edit sees them. Enter keeps the indent, Tab
/// inserts two spaces or indents the selected lines, Shift+Tab outdents them, and Ctrl+/ toggles
/// comments on them.
fn edit_keys(ui: &egui::Ui, text: &mut String, id: egui::Id) {
    let ctx = ui.ctx().clone();
    let Some((start, end)) = selection(&ctx, id) else {
        return;
    };
    if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter)) {
        let line = newline_indent(text, start);
        replace(text, start, end, &line);
        set_selection(&ctx, id, start + line.chars().count(), start + line.chars().count());
    } else if ui.input_mut(|i| i.consume_key(Modifiers::SHIFT, Key::Tab)) {
        apply_block(&ctx, id, text, start, end, Block::Outdent);
    } else if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Tab)) {
        if start == end {
            replace(text, start, end, "  ");
            set_selection(&ctx, id, start + 2, start + 2);
        } else {
            apply_block(&ctx, id, text, start, end, Block::Indent);
        }
    } else if ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Slash)) {
        apply_block(&ctx, id, text, start, end, Block::Comment);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Block {
    Indent,
    Outdent,
    Comment,
}

fn apply_block(ctx: &egui::Context, id: egui::Id, text: &mut String, start: usize, end: usize, kind: Block) {
    let (edited, from, to) = block(text, start, end, kind);
    *text = edited;
    set_selection(ctx, id, from, to);
}

/// Applies `kind` to the whole lines that chars `start..end` touch. Returns the new text and the
/// chars that now cover those lines.
fn block(text: &str, start: usize, end: usize, kind: Block) -> (String, usize, usize) {
    let chars: Vec<char> = text.chars().collect();
    // egui keeps the selection in its own memory, so it can outlive a text that was replaced by a
    // shorter one (a reload, a reset). Clamp it rather than index past the end.
    let end = end.min(chars.len());
    let start = start.min(end);
    // A selection that ends at the start of a line leaves that line out.
    let end = if end > start && chars[end - 1] == '\n' {
        end - 1
    } else {
        end
    };
    let first = chars[..start].iter().rposition(|&c| c == '\n').map_or(0, |i| i + 1);
    let last = chars[end..]
        .iter()
        .position(|&c| c == '\n')
        .map_or(chars.len(), |i| end + i);
    let block: String = chars[first..last].iter().collect();
    let lines: Vec<String> = block.split('\n').map(str::to_string).collect();
    let edited: Vec<String> = match kind {
        Block::Indent => lines
            .iter()
            .map(|l| if l.is_empty() { l.clone() } else { format!("  {l}") })
            .collect(),
        Block::Outdent => lines
            .iter()
            .map(|l| {
                let spaces = l.chars().take_while(|&c| c == ' ').count().min(2);
                l[spaces..].to_string()
            })
            .collect(),
        Block::Comment => {
            // Indentation counts ASCII spaces and tabs only, so the byte offsets below always fall
            // on a char boundary (a line may start with a wide space such as U+3000).
            let indent_of = |l: &str| l.len() - l.trim_start_matches([' ', '\t']).len();
            let content = || lines.iter().filter(|l| !l.trim().is_empty());
            let commented = content().all(|l| l[indent_of(l)..].starts_with('#'));
            let min = content().map(|l| indent_of(l)).min().unwrap_or(0);
            lines
                .iter()
                .map(|l| {
                    if l.trim().is_empty() {
                        return l.clone();
                    }
                    let indent = indent_of(l);
                    if commented {
                        let rest = &l[indent..];
                        let stripped = rest
                            .strip_prefix("# ")
                            .or_else(|| rest.strip_prefix('#'))
                            .unwrap_or(rest);
                        format!("{}{stripped}", &l[..indent])
                    } else {
                        format!("{}# {}", &l[..min], &l[min..])
                    }
                })
                .collect()
        }
    };
    let joined = edited.join("\n");
    let mut out: String = chars[..first].iter().collect();
    out.push_str(&joined);
    out.extend(chars[last..].iter());
    (out, first, first + joined.chars().count())
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Token {
    Plain,
    Key,
    Punct,
    String,
    Number,
    Keyword,
    Comment,
}

fn token_color(token: Token, p: &Palette) -> Color32 {
    match token {
        Token::Plain => p.text,
        Token::Key => p.accent,
        Token::String => p.ok,
        Token::Number => p.pending,
        Token::Keyword => p.warning,
        Token::Punct | Token::Comment => p.muted,
    }
}

/// Splits one line into coloured pieces. The pieces, in order, make up the whole line.
fn tokens(line: &str) -> Vec<(Token, &str)> {
    let (code, comment) = line.split_at(comment_start(line).unwrap_or(line.len()));
    let mut out = Vec::new();
    let mut rest = code;
    // Indentation and `- ` list markers come before the content.
    loop {
        let trimmed = rest.trim_start();
        out.push((Token::Plain, &rest[..rest.len() - trimmed.len()]));
        if trimmed == "-" || trimmed.starts_with("- ") {
            out.push((Token::Punct, &trimmed[..1]));
            rest = &trimmed[1..];
        } else {
            rest = trimmed;
            break;
        }
    }
    if let Some(idx) = key_colon(rest) {
        out.push((Token::Key, &rest[..idx]));
        out.push((Token::Punct, ":"));
        rest = &rest[idx + 1..];
        let trimmed = rest.trim_start();
        out.push((Token::Plain, &rest[..rest.len() - trimmed.len()]));
        rest = trimmed;
    }
    out.push((classify(rest), rest));
    if !comment.is_empty() {
        out.push((Token::Comment, comment));
    }
    out
}

/// A `#` that starts a comment: at the start of the line, or after a space.
fn comment_start(line: &str) -> Option<usize> {
    let mut after_space = true;
    for (i, c) in line.char_indices() {
        if c == '#' && after_space {
            return Some(i);
        }
        after_space = c == ' ' || c == '\t';
    }
    None
}

/// The position of the colon that ends a key: a colon followed by a space or the end of the line.
fn key_colon(content: &str) -> Option<usize> {
    let idx = content.find(':')?;
    let after = &content[idx + 1..];
    (idx > 0 && (after.is_empty() || after.starts_with(' '))).then_some(idx)
}

/// The colour of a plain value by what it looks like.
fn classify(value: &str) -> Token {
    let v = value.trim_end();
    let digit = |c: Option<char>| c.is_some_and(|c| c.is_ascii_digit());
    let mut chars = v.chars();
    if v.starts_with('"') || v.starts_with('\'') {
        Token::String
    } else if matches!(v, "true" | "false" | "null" | "yes" | "no" | "on" | "off" | "~") {
        Token::Keyword
    } else if digit(chars.next()) || (v.starts_with('-') && digit(chars.next())) {
        Token::Number
    } else if matches!(v, "|" | ">" | "|-" | ">-") {
        Token::Punct
    } else {
        Token::Plain
    }
}

/// The editor's text with YAML colours, for the text edit's layouter and read-only previews.
pub(super) fn highlighted(ui: &egui::Ui, text: &str, wrap: f32, p: &Palette) -> std::sync::Arc<Galley> {
    let font = egui::TextStyle::Monospace.resolve(ui.style());
    let mut job = LayoutJob::default();
    job.wrap.max_width = wrap;
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            job.append("\n", 0.0, TextFormat::simple(font.clone(), p.text));
        }
        for (token, piece) in tokens(line) {
            let mut format = TextFormat::simple(font.clone(), token_color(token, p));
            format.italics = token == Token::Comment;
            job.append(piece, 0.0, format);
        }
    }
    ui.fonts_mut(|f| f.layout_job(job))
}

/// A YAML document for reading: the same colours and line numbers as the editor, but no editing, and
/// the text can still be selected and copied. The Edit and Create tabs of the dock are where changes
/// are made.
pub fn view(ui: &mut egui::Ui, text: &str, p: &Palette) {
    view_with_height(ui, text, 0.0, p);
}

/// A read-only editor with room reserved for inspecting a longer document.
pub fn view_with_height(ui: &mut egui::Ui, text: &str, height: f32, p: &Palette) {
    let mut buffer: &str = text;
    let mut layout = |ui: &egui::Ui, buf: &dyn TextBuffer, wrap: f32| highlighted(ui, buf.as_str(), wrap, p);
    let output = egui::TextEdit::multiline(&mut buffer)
        .code_editor()
        .min_size(egui::vec2(0.0, height))
        .margin(Margin {
            left: GUTTER as i8,
            right: 6,
            top: 4,
            bottom: 4,
        })
        .layouter(&mut layout)
        .desired_width(f32::INFINITY)
        .show(ui);
    paint_lines(ui, &output, None, p);
}

/// Line numbers in the gutter, and a faint band behind the caret's line.
fn paint_lines(ui: &egui::Ui, output: &egui::text_edit::TextEditOutput, caret: Option<Rect>, p: &Palette) {
    let painter = ui.painter();
    let origin = output.galley_pos;
    if let Some(caret) = caret {
        let band = Rect::from_min_size(
            egui::pos2(output.response.rect.left(), origin.y + caret.top()),
            egui::vec2(output.response.rect.width(), caret.height()),
        );
        painter.rect_filled(band, 0.0, p.accent.gamma_multiply(0.08));
    }
    let rows = &output.galley.rows;
    let mut line = 0;
    for (i, row) in rows.iter().enumerate() {
        // A wrapped continuation shares its line's number.
        if i > 0 && !rows[i - 1].ends_with_newline {
            continue;
        }
        line += 1;
        let current = caret.is_some_and(|c| (row.pos.y - c.top()).abs() < 1.0);
        painter.text(
            egui::pos2(origin.x - 10.0, origin.y + row.pos.y),
            Align2::RIGHT_TOP,
            line.to_string(),
            FontId::monospace(11.5),
            if current { p.text } else { p.muted },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The caret at the end of `text`.
    fn end(text: &str) -> usize {
        text.chars().count()
    }

    #[tokio::test]
    async fn offline_editors_never_start_a_schema_request() {
        let ctx = egui::Context::default();
        let conn = crate::demo::connection(ctx.clone()).unwrap();
        let mut editor = Editor::default();
        editor.poll_schema(&ctx, "apiVersion: apps/v1\nkind: Deployment\n", &conn);
        assert!(editor.fetching.is_none());
    }

    #[test]
    fn completion_uses_the_schema_of_its_connection() {
        let a = schema::Cache::default();
        let b = schema::Cache::default();
        let doc = |field: &str| {
            Arc::new(serde_json::json!({
                "components": {"schemas": {"Widget": {
                    "x-kubernetes-group-version-kind": [{"group": "example.io", "version": "v1", "kind": "Widget"}],
                    "properties": {"spec": {"properties": {field: {"type": "string"}}}}
                }}}
            }))
        };
        a.remember("example.io/v1", Some(doc("alpha")));
        b.remember("example.io/v1", Some(doc("beta")));
        let text = "apiVersion: example.io/v1\nkind: Widget\nspec:\n  ";
        assert_eq!(complete(text, end(text), &a).unwrap().items[0].label, "alpha");
        assert_eq!(complete(text, end(text), &b).unwrap().items[0].label, "beta");
        b.remember("example.io/v1", None);
        assert!(complete(text, end(text), &b).is_none());
        assert_eq!(complete(text, end(text), &a).unwrap().items[0].label, "alpha");
    }

    #[test]
    fn a_key_under_a_map_and_a_list_item_gets_its_path() {
        let text = "spec:\n  containers:\n    - name: a\n      im";
        let spot = spot(text, end(text)).unwrap();
        assert_eq!(
            spot.path,
            [Seg::Field("spec".into()), Seg::Field("containers".into()), Seg::Item]
        );
        assert_eq!(spot.prefix, "im");
        assert!(!spot.on_value);
    }

    #[test]
    fn a_sibling_item_is_not_an_ancestor() {
        let text = "spec:\n  containers:\n    - name: a\n    - na";
        let spot = spot(text, end(text)).unwrap();
        assert_eq!(
            spot.path,
            [Seg::Field("spec".into()), Seg::Field("containers".into()), Seg::Item]
        );
        assert_eq!(spot.prefix, "na");
    }

    #[test]
    fn a_value_is_completed_after_the_colon_and_space() {
        let text = "spec:\n  strategy:\n    type: Re";
        let spot = spot(text, end(text)).unwrap();
        assert!(spot.on_value);
        assert_eq!(spot.prefix, "Re");
        assert_eq!(spot.path.last(), Some(&Seg::Field("type".into())));
    }

    #[test]
    fn a_url_is_not_a_key() {
        assert!(spot("http://x", end("http://x")).is_none());
    }

    #[test]
    fn enter_indents_to_the_key_and_deeper_after_a_block() {
        assert_eq!(
            newline_indent("spec:\n  replicas: 1", end("spec:\n  replicas: 1")),
            "\n  "
        );
        assert_eq!(newline_indent("spec:", 5), "\n  ");
        assert_eq!(newline_indent("  - name: a", end("  - name: a")), "\n    ");
    }

    #[test]
    fn top_level_type_is_read_from_the_manifest() {
        let text = "apiVersion: apps/v1\nkind: 'Deployment'\nmetadata:\n  kind: nested\n";
        assert_eq!(top_value(text, "apiVersion").as_deref(), Some("apps/v1"));
        assert_eq!(top_value(text, "kind").as_deref(), Some("Deployment"));
    }

    #[test]
    fn tab_inserts_two_spaces_and_indents_the_selected_lines() {
        let text = "a:\nb: 1\nc: 2";
        // Select from the middle of line two to the end: lines two and three are indented.
        let (out, from, to) = block(text, 4, text.chars().count(), Block::Indent);
        assert_eq!(out, "a:\n  b: 1\n  c: 2");
        assert_eq!((from, to), (3, out.chars().count()));
    }

    #[test]
    fn shift_tab_outdents_at_most_two_spaces() {
        let (out, ..) = block("    x\n y\nz", 0, 8, Block::Outdent);
        assert_eq!(out, "  x\ny\nz");
    }

    #[test]
    fn ctrl_slash_comments_and_uncomments_the_lines() {
        let (out, ..) = block("  a: 1\n  b: 2", 0, 13, Block::Comment);
        assert_eq!(out, "  # a: 1\n  # b: 2");
        let (back, ..) = block(&out, 0, out.chars().count(), Block::Comment);
        assert_eq!(back, "  a: 1\n  b: 2");
    }

    #[test]
    fn commenting_lines_that_start_with_a_wide_space_does_not_panic() {
        let text = "  a: 1\n\u{3000}b: 2";
        let (out, ..) = block(text, 0, text.chars().count(), Block::Comment);
        assert_eq!(out, "#   a: 1\n# \u{3000}b: 2");
    }

    #[test]
    fn a_selection_left_over_from_a_longer_text_is_clamped() {
        for kind in [Block::Indent, Block::Outdent, Block::Comment] {
            let (out, from, to) = block("a: 1", 40, 90, kind);
            assert!(from <= to && to <= out.chars().count(), "{kind:?}");
        }
    }

    #[test]
    fn highlighting_covers_every_char_of_a_line() {
        for line in [
            "  - name: \"web\" # the name",
            "replicas: 3",
            "",
            "# note",
            "- true",
            "image: http://x",
        ] {
            let joined: String = tokens(line).iter().map(|(_, piece)| *piece).collect();
            assert_eq!(joined, line);
        }
        let kinds: Vec<Token> = tokens("  key: 3 # n").iter().map(|(t, _)| *t).collect();
        assert!(kinds.contains(&Token::Key) && kinds.contains(&Token::Number) && kinds.contains(&Token::Comment));
    }

    #[test]
    fn replace_works_on_chars_not_bytes() {
        let mut text = String::from("name: café");
        replace(&mut text, 6, 10, "x");
        assert_eq!(text, "name: x");
    }
}
