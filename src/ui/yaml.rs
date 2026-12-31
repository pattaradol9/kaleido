//! The YAML editor behind the Edit and Create tabs. It completes field names and enum values from
//! the cluster's own schemas, indents the next line on Enter, and says what the completion list
//! would replace. The formatting itself is in [`crate::k8s::util::format_yaml`].

use super::{Button, Icon, find_field, margin, margin_xy, radius, size, space, text as ui_text, text_field};
use std::sync::Arc;

use eframe::egui::{
    self, Align, Align2, Color32, CursorIcon, FontId, Galley, Key, Margin, Modifiers, Rect, Sense, Stroke, TextBuffer,
    text::{CCursor, CCursorRange, LayoutJob, TextFormat},
};
use serde_json::Value;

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
    /// State for the Ctrl+F / Ctrl+H find and replace bar.
    find: FindState,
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
            find: FindState::default(),
        }
    }
}

#[derive(Default)]
struct FindState {
    open: bool,
    replace_open: bool,
    query: String,
    replace: String,
    case_sensitive: bool,
    whole_word: bool,
    regex: bool,
    pattern: Option<regex::Regex>,
    error: Option<String>,
    compiled_key: Option<(String, bool, bool, bool)>,
    /// Matches as byte ranges `(start, end)` in the editor text.
    matches: Vec<(usize, usize)>,
    /// Matches as char ranges `(start, end)` matching `matches`.
    char_matches: Vec<(usize, usize)>,
    text_sig: u64,
    current: usize,
    focus_input: bool,
    focus_editor: bool,
    scroll_to_match: bool,
}

impl FindState {
    fn sync(&mut self, text: &str, prefer_from_byte: Option<usize>) {
        let key = (self.query.clone(), self.case_sensitive, self.whole_word, self.regex);
        let pattern_changed = self.compiled_key.as_ref() != Some(&key);
        if pattern_changed {
            self.compiled_key = Some(key);
            match compile_pattern(&self.query, self.case_sensitive, self.whole_word, self.regex) {
                Ok(pattern) => {
                    self.pattern = pattern;
                    self.error = None;
                }
                Err(err) => {
                    self.pattern = None;
                    self.error = Some(err);
                }
            }
        }
        let sig = hash_text(text);
        if pattern_changed || self.text_sig != sig {
            self.text_sig = sig;
            if let Some(pattern) = &self.pattern {
                let (bytes, chars) = find_matches(text, pattern);
                self.matches = bytes;
                self.char_matches = chars;
            } else {
                self.matches.clear();
                self.char_matches.clear();
            }
            if self.matches.is_empty() {
                self.current = 0;
            } else if let Some(from) = prefer_from_byte {
                self.current = self.matches.iter().position(|&(start, _)| start >= from).unwrap_or(0);
            } else if self.current >= self.matches.len() {
                self.current = self.matches.len() - 1;
            }
        }
    }

    fn next(&mut self) {
        if !self.matches.is_empty() {
            self.current = (self.current + 1) % self.matches.len();
            self.scroll_to_match = true;
        }
    }

    fn prev(&mut self) {
        if !self.matches.is_empty() {
            self.current = (self.current + self.matches.len() - 1) % self.matches.len();
            self.scroll_to_match = true;
        }
    }

    fn replace_current(&mut self, text: &mut String) -> bool {
        let Some(&(start, end)) = self.matches.get(self.current) else {
            return false;
        };
        let replacement = if self.regex {
            self.pattern
                .as_ref()
                .map(|p| p.replace(&text[start..end], self.replace.as_str()).into_owned())
                .unwrap_or_else(|| self.replace.clone())
        } else {
            self.replace.clone()
        };
        text.replace_range(start..end, &replacement);
        self.text_sig = 0;
        self.sync(text, Some(start + replacement.len()));
        self.scroll_to_match = true;
        true
    }

    fn replace_all(&mut self, text: &mut String) -> usize {
        if self.matches.is_empty() {
            return 0;
        }
        let count = self.matches.len();
        if self.regex {
            if let Some(pattern) = &self.pattern {
                let replaced = pattern.replace_all(text, self.replace.as_str()).into_owned();
                *text = replaced;
            }
        } else {
            let mut out = String::with_capacity(text.len());
            let mut last = 0;
            for &(start, end) in &self.matches {
                out.push_str(&text[last..start]);
                out.push_str(&self.replace);
                last = end;
            }
            out.push_str(&text[last..]);
            *text = out;
        }
        self.text_sig = 0;
        self.sync(text, None);
        count
    }
}

fn hash_text(text: &str) -> u64 {
    // FNV-1a: fast, zero-allocation signature to detect editor edits between frames.
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in text.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn compile_pattern(
    query: &str,
    case_sensitive: bool,
    whole_word: bool,
    is_regex: bool,
) -> Result<Option<regex::Regex>, String> {
    if query.is_empty() {
        return Ok(None);
    }
    let mut pattern = if is_regex {
        query.to_string()
    } else {
        regex::escape(query)
    };
    if whole_word {
        pattern = format!(r"\b{{start-half}}(?:{pattern})\b{{end-half}}");
    }
    regex::RegexBuilder::new(&pattern)
        .case_insensitive(!case_sensitive)
        .build()
        .map(Some)
        .map_err(|err| err.to_string())
}

type MatchRanges = Vec<(usize, usize)>;

fn find_matches(text: &str, pattern: &regex::Regex) -> (MatchRanges, MatchRanges) {
    let mut bytes = Vec::new();
    let mut chars = Vec::new();
    let mut byte_cursor = 0;
    let mut char_cursor = 0;
    for m in pattern.find_iter(text) {
        if m.start() == m.end() {
            continue;
        }
        char_cursor += text[byte_cursor..m.start()].chars().count();
        let c_start = char_cursor;
        char_cursor += text[m.start()..m.end()].chars().count();
        let c_end = char_cursor;
        byte_cursor = m.end();
        bytes.push((m.start(), m.end()));
        chars.push((c_start, c_end));
    }
    (bytes, chars)
}

/// Compact inline toggle painted inside the Find input border, matching VS Code's `Aa`/`ab`/`.*`.
fn inline_find_toggle(ui: &mut egui::Ui, icon: Icon, label: &str, selected: &mut bool, p: &Palette) -> bool {
    let dim = egui::vec2(20.0, 20.0);
    let (rect, response) = ui.allocate_exact_size(dim, Sense::click());
    let response = response.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(label);
    let clicked = response.clicked();
    *selected ^= clicked;
    if *selected {
        ui.painter()
            .rect_filled(rect, radius::S, p.tint(p.accent, p.panel, 0.28));
        ui.painter().rect_stroke(
            rect,
            radius::S,
            Stroke::new(1.0, p.accent.gamma_multiply(0.7)),
            egui::StrokeKind::Inside,
        );
    } else if response.hovered() {
        ui.painter().rect_filled(rect, radius::S, p.hover());
    }
    let color = if *selected { p.text } else { p.muted };
    icon.paint(ui.painter(), rect.center(), 13.0, color);
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, ui.is_enabled(), *selected, label));
    clicked
}

/// Slim vertical chevron strip on the left edge of the find popup, spanning one or two rows.
fn toggle_replace_strip(ui: &mut egui::Ui, expanded: bool, height: f32, p: &Palette) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(18.0, height), Sense::click());
    let response = response
        .on_hover_cursor(CursorIcon::PointingHand)
        .on_hover_text("Toggle Replace (Ctrl+H)");
    if response.hovered() {
        ui.painter().rect_filled(rect, radius::S, p.hover());
    }
    let icon = if expanded {
        Icon::ChevronDown
    } else {
        Icon::ChevronRight
    };
    icon.paint(
        ui.painter(),
        rect.center(),
        super::glyph::SIZE_S,
        if response.hovered() { p.text } else { p.muted },
    );
    response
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

    /// Whether the find bar is currently open.
    pub fn find_open(&self) -> bool {
        self.find.open
    }

    /// Toggles the find bar open/closed (used by the toolbar search icon button).
    pub fn toggle_find(&mut self, ctx: &egui::Context, text: &str) {
        if self.find.open {
            self.find.open = false;
            self.find.focus_editor = true;
        } else {
            self.open_find(ctx, text, false);
        }
    }

    /// Draws the VS Code-style find (and replace) popup anchored to the top-right corner of the
    /// editor area, and handles Ctrl+F / Ctrl+H / F3 shortcuts. Because it floats in a foreground
    /// `Area`, opening or closing it never shifts the YAML text vertically.
    pub fn show_find_bar(&mut self, ui: &mut egui::Ui, text: &mut String, editable: bool, p: &Palette) {
        let ctx = ui.ctx().clone();
        if ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::F)) {
            self.open_find(&ctx, text, false);
        }
        if editable && ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::H)) {
            self.open_find(&ctx, text, true);
        }
        if !self.find.open {
            return;
        }
        if ui.input_mut(|i| i.consume_key(Modifiers::SHIFT, Key::F3)) {
            self.find.prev();
        } else if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::F3)) {
            self.find.next();
        }
        if !editable {
            self.find.replace_open = false;
        }

        let viewport = ui.available_rect_before_wrap();
        let popup_pos = egui::pos2(viewport.right() - space::M, viewport.top() + space::XS);
        // Reserve a fixed slot for the match count ("No results" / "1 of 2") so the popup width
        // never shifts while typing or clearing the search query.
        const RESULT_SLOT: f32 = 76.0;
        const INPUT_MAX: f32 = 236.0;
        let chrome_w = 18.0 + space::XS + space::S + RESULT_SLOT + space::XS + 3.0 * size::CONTROL + 2.0 * space::XS;
        let input_width = (viewport.width() - chrome_w - 2.0 * space::M).clamp(120.0, INPUT_MAX);
        let caret_byte = selection(&ctx, self.id).map(|(start, _)| byte_at(text, start));

        let mut close = false;
        let mut changed = false;
        let mut do_replace = false;
        let mut do_replace_all = false;
        let mut enter_dir = None;

        egui::Area::new(self.id.with("find-popup"))
            .order(egui::Order::Foreground)
            .pivot(Align2::RIGHT_TOP)
            .fixed_pos(popup_pos)
            .show(&ctx, |ui| {
                egui::Frame::new()
                    .fill(p.panel)
                    .stroke(Stroke::new(1.0, p.border))
                    .corner_radius(radius::M)
                    .inner_margin(margin_xy(space::XS, space::XS))
                    .shadow(egui::Shadow {
                        offset: [0, 6],
                        blur: 18,
                        spread: 0,
                        color: Color32::from_black_alpha(90),
                    })
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(space::XS, space::XS);
                        let rows = if editable && self.find.replace_open { 2.0 } else { 1.0 };
                        let strip_h = rows * size::CONTROL + (rows - 1.0) * space::XS;

                        ui.horizontal(|ui| {
                            if editable && toggle_replace_strip(ui, self.find.replace_open, strip_h, p).clicked() {
                                self.find.replace_open = !self.find.replace_open;
                            }

                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing = egui::vec2(space::XS, space::XS);

                                // Row 1: [ Find    Aa ab .* ]  [result slot]  ↑ ↓ ×
                                ui.horizontal(|ui| {
                                    ui.set_height(size::CONTROL);
                                    ui.spacing_mut().interact_size.y = size::CONTROL;

                                    let prev_query = self.find.query.clone();
                                    let (field, opts_changed) =
                                        find_field(ui, &mut self.find.query, "Find", input_width, p, |ui| {
                                            // Right-to-left order: .* then ab then Aa
                                            let r =
                                                inline_find_toggle(ui, Icon::Regex, "Regex", &mut self.find.regex, p);
                                            let w = inline_find_toggle(
                                                ui,
                                                Icon::WholeWord,
                                                "Whole word",
                                                &mut self.find.whole_word,
                                                p,
                                            );
                                            let c = inline_find_toggle(
                                                ui,
                                                Icon::MatchCase,
                                                "Match case",
                                                &mut self.find.case_sensitive,
                                                p,
                                            );
                                            r || w || c
                                        });
                                    if self.find.query != prev_query || opts_changed {
                                        changed = true;
                                    }

                                    if self.find.focus_input {
                                        self.find.focus_input = false;
                                        field.request_focus();
                                        let len = self.find.query.chars().count();
                                        set_selection(&ctx, field.id, 0, len);
                                    }

                                    // Handle Enter / Shift+Enter inside the find input (egui drops focus on Enter).
                                    if field.has_focus() || field.lost_focus() {
                                        enter_dir = ui.input(|i| {
                                            i.events.iter().find_map(|event| match event {
                                                egui::Event::Key {
                                                    key: Key::Enter,
                                                    pressed: true,
                                                    modifiers,
                                                    ..
                                                } => Some(modifiers.shift),
                                                _ => None,
                                            })
                                        });
                                        if enter_dir.is_some() {
                                            field.request_focus();
                                        }
                                        if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                                            close = true;
                                        }
                                    }

                                    if changed {
                                        self.find.sync(text, caret_byte);
                                        self.find.scroll_to_match = true;
                                    } else {
                                        self.find.sync(text, None);
                                    }

                                    // Fixed reserved slot for match count / status.
                                    ui.add_space(space::S - space::XS);
                                    let (slot_rect, _) =
                                        ui.allocate_exact_size(egui::vec2(RESULT_SLOT, size::CONTROL), Sense::hover());
                                    if let Some(err) = &self.find.error {
                                        let resp = ui.interact(slot_rect, self.id.with("find-err"), Sense::hover());
                                        ui.painter().text(
                                            slot_rect.left_center(),
                                            Align2::LEFT_CENTER,
                                            "Invalid regex",
                                            FontId::proportional(ui_text::S),
                                            p.error,
                                        );
                                        resp.on_hover_text(err);
                                    } else if !self.find.query.is_empty() && self.find.matches.is_empty() {
                                        ui.painter().text(
                                            slot_rect.left_center(),
                                            Align2::LEFT_CENTER,
                                            "No results",
                                            FontId::proportional(ui_text::S),
                                            p.error,
                                        );
                                    } else if !self.find.matches.is_empty() {
                                        let status =
                                            format!("{} of {}", self.find.current + 1, self.find.matches.len());
                                        ui.painter().text(
                                            slot_rect.left_center(),
                                            Align2::LEFT_CENTER,
                                            status,
                                            FontId::proportional(ui_text::S),
                                            p.muted,
                                        );
                                    }

                                    let has_matches = !self.find.matches.is_empty();
                                    if ui
                                        .add_enabled(
                                            has_matches,
                                            Button::new("", p).icon(Icon::ChevronUp).square().name("Previous match"),
                                        )
                                        .on_hover_text("Previous match (Shift+Enter / Shift+F3)")
                                        .clicked()
                                        || enter_dir == Some(true)
                                    {
                                        self.find.prev();
                                    }
                                    if ui
                                        .add_enabled(
                                            has_matches,
                                            Button::new("", p).icon(Icon::ChevronDown).square().name("Next match"),
                                        )
                                        .on_hover_text("Next match (Enter / F3)")
                                        .clicked()
                                        || enter_dir == Some(false)
                                    {
                                        self.find.next();
                                    }
                                    if ui
                                        .add(Button::new("", p).icon(Icon::Close).square().name("Close find"))
                                        .on_hover_text("Close (Esc)")
                                        .clicked()
                                    {
                                        close = true;
                                    }
                                });

                                // Row 2: [ Replace ]  [Replace] [Replace All]
                                if editable && self.find.replace_open {
                                    ui.horizontal(|ui| {
                                        ui.set_height(size::CONTROL);
                                        ui.spacing_mut().interact_size.y = size::CONTROL;

                                        let field = text_field(ui, &mut self.find.replace, "Replace", input_width);
                                        if field.has_focus()
                                            && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape))
                                        {
                                            close = true;
                                        }
                                        ui.add_space(space::S - space::XS);
                                        let has_matches = !self.find.matches.is_empty();
                                        if ui
                                            .add_enabled(
                                                has_matches,
                                                Button::new("", p).icon(Icon::Replace).square().name("Replace"),
                                            )
                                            .on_hover_text("Replace")
                                            .clicked()
                                        {
                                            do_replace = true;
                                        }
                                        if ui
                                            .add_enabled(
                                                has_matches,
                                                Button::new("", p).icon(Icon::ReplaceAll).square().name("Replace All"),
                                            )
                                            .on_hover_text("Replace All")
                                            .clicked()
                                        {
                                            do_replace_all = true;
                                        }
                                    });
                                }
                            });
                        });
                    });
            });

        if do_replace {
            self.find.replace_current(text);
        } else if do_replace_all {
            self.find.replace_all(text);
        }

        if close {
            self.find.open = false;
            self.find.focus_editor = true;
        }
    }

    fn open_find(&mut self, ctx: &egui::Context, text: &str, with_replace: bool) {
        if let Some((start, end)) = selection(ctx, self.id)
            && start < end
        {
            let from = byte_at(text, start);
            let to = byte_at(text, end);
            let selected = &text[from..to];
            if !selected.contains('\n') {
                self.find.query = selected.to_string();
                self.find.regex = false;
            }
        }
        self.find.open = true;
        if with_replace {
            self.find.replace_open = true;
        }
        self.find.focus_input = true;
        let caret_byte = selection(ctx, self.id).map(|(start, _)| byte_at(text, start));
        self.find.sync(text, caret_byte);
        self.find.scroll_to_match = true;
    }

    /// Draws the editor over `text`, with line numbers in every case. The schema for its apiVersion
    /// is fetched on first use. When `editable` is false the text is shown read-only: it can still
    /// be selected and copied, but no key or completion changes it.
    pub fn show(&mut self, ui: &mut egui::Ui, text: &mut String, conn: &Connection, editable: bool, p: &Palette) {
        let ctx = ui.ctx().clone();
        let id = self.id;
        self.poll_schema(&ctx, text, conn);

        if self.find.focus_editor {
            self.find.focus_editor = false;
            ctx.memory_mut(|m| m.request_focus(id));
        }

        let focused = editable && ui.memory(|m| m.has_focus(id));
        let caret = egui::TextEdit::load_state(&ctx, id)
            .and_then(|s| s.cursor.char_range())
            .map(|r| r.primary.index.0);
        if focused {
            self.take_keys(ui, text, id, caret, &conn.schemas);
        }

        if self.find.open {
            self.find.sync(text, None);
        }
        let matches = if self.find.open {
            self.find.matches.as_slice()
        } else {
            &[]
        };
        let active_match = (self.find.open && !self.find.matches.is_empty()).then_some(self.find.current);
        let mut layout = |ui: &egui::Ui, buf: &dyn TextBuffer, wrap: f32| {
            highlighted_with_matches(ui, buf.as_str(), wrap, p, matches, active_match)
        };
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
        if self.find.open && self.find.scroll_to_match {
            self.find.scroll_to_match = false;
            if let Some(&(start, end)) = self.find.char_matches.get(self.find.current) {
                let r_start = output.galley.pos_from_cursor(CCursor::new(start));
                let r_end = output.galley.pos_from_cursor(CCursor::new(end));
                let min = output.galley_pos
                    + egui::pos2(r_start.min.x.min(r_end.min.x), r_start.min.y.min(r_end.min.y)).to_vec2();
                let max = output.galley_pos
                    + egui::pos2(r_start.max.x.max(r_end.max.x), r_start.max.y.max(r_end.max.y)).to_vec2();
                let match_rect = Rect::from_min_max(min, max).expand2(egui::vec2(0.0, space::L));
                ui.scroll_to_rect(match_rect, Some(Align::Center));
            }
        }
        let caret_rect = caret
            .filter(|_| focused)
            .map(|c| output.galley.pos_from_cursor(CCursor::new(c)))
            .or_else(|| {
                self.find
                    .open
                    .then(|| self.find.char_matches.get(self.find.current))
                    .flatten()
                    .map(|&(start, _)| output.galley.pos_from_cursor(CCursor::new(start)))
            });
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
    highlighted_with_matches(ui, text, wrap, p, &[], None)
}

fn highlighted_with_matches(
    ui: &egui::Ui,
    text: &str,
    wrap: f32,
    p: &Palette,
    matches: &[(usize, usize)],
    active: Option<usize>,
) -> std::sync::Arc<Galley> {
    let font = egui::TextStyle::Monospace.resolve(ui.style());
    let mut job = LayoutJob::default();
    job.wrap.max_width = wrap;
    // The layouter also runs on text typed since the matches were found. When a range no longer
    // falls on characters, nothing is highlighted until the next frame has searched again.
    let fits = matches.iter().all(|&(start, end)| text.get(start..end).is_some());
    let matches = if fits { matches } else { &[] };
    let match_bg = p.warning.gamma_multiply(0.24);
    let active_bg = p.warning.gamma_multiply(0.55);
    let mut mi = 0;
    let mut byte_pos = 0;
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            job.append("\n", 0.0, TextFormat::simple(font.clone(), p.text));
            byte_pos += 1;
        }
        for (token, piece) in tokens(line) {
            let mut format = TextFormat::simple(font.clone(), token_color(token, p));
            format.italics = token == Token::Comment;
            if matches.is_empty() {
                job.append(piece, 0.0, format);
                byte_pos += piece.len();
                continue;
            }
            let p_start = byte_pos;
            let p_end = byte_pos + piece.len();
            let mut cursor = p_start;
            while mi < matches.len() && matches[mi].1 <= p_start {
                mi += 1;
            }
            let mut scan = mi;
            while scan < matches.len() && matches[scan].0 < p_end {
                let (m_start, m_end) = matches[scan];
                if m_start > cursor {
                    let slice = &text[cursor..m_start];
                    job.append(slice, 0.0, format.clone());
                    cursor = m_start;
                }
                let hi_end = m_end.min(p_end);
                if hi_end > cursor {
                    let mut hi_format = format.clone();
                    hi_format.background = if active == Some(scan) { active_bg } else { match_bg };
                    job.append(&text[cursor..hi_end], 0.0, hi_format);
                    cursor = hi_end;
                }
                if m_end <= p_end {
                    scan += 1;
                } else {
                    break;
                }
            }
            if cursor < p_end {
                job.append(&text[cursor..p_end], 0.0, format);
            }
            mi = scan;
            byte_pos = p_end;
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
        // A long document has thousands of lines; only those on screen are laid out.
        let top = origin.y + row.pos.y;
        if !ui
            .clip_rect()
            .y_range()
            .intersects(egui::Rangef::new(top, top + row.height()))
        {
            continue;
        }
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

    #[test]
    fn matches_left_from_before_an_edit_are_skipped_not_sliced() {
        egui::__run_test_ui(|ui| {
            let p = &crate::theme::THEMES[0].palette;
            // Found at 1..3 in "a: b"; the text is now Thai, where 1 and 3 split characters.
            for matches in [[(1, 3)], [(0, 1)], [(3, 4)], [(0, 400)]] {
                highlighted_with_matches(ui, "ไทย: ค่า", 400.0, p, &matches, Some(0));
            }
        });
    }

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

    #[test]
    fn find_matches_supports_case_whole_word_and_regex() {
        let text = "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: api-server\n  apiVersion: v1\n";
        let mut find = FindState {
            query: "apiversion".into(),
            ..Default::default()
        };
        find.sync(text, None);
        assert_eq!(find.matches.len(), 2);

        find.case_sensitive = true;
        find.sync(text, None);
        assert_eq!(find.matches.len(), 0);

        find.query = "apiVersion".into();
        find.sync(text, None);
        assert_eq!(find.matches.len(), 2);

        find.query = "api".into();
        find.whole_word = true;
        find.sync(text, None);
        // Matches `api` in `api-server`, not `apiVersion`.
        assert_eq!(find.matches.len(), 1);
        let (s, e) = find.matches[0];
        assert_eq!(&text[s..e], "api");

        find.whole_word = false;
        find.regex = true;
        find.query = r"v\d+".into();
        find.sync(text, None);
        assert_eq!(find.matches.len(), 2);
    }

    #[test]
    fn find_reports_invalid_regex_without_panicking() {
        let mut find = FindState {
            query: "[unclosed".into(),
            regex: true,
            ..Default::default()
        };
        find.sync("kind: Pod\n", None);
        assert!(find.error.is_some());
        assert!(find.matches.is_empty());
    }

    #[test]
    fn find_navigation_wraps_around() {
        let mut find = FindState {
            query: "a".into(),
            ..Default::default()
        };
        find.sync("a b a c a", None);
        assert_eq!(find.matches.len(), 3);
        assert_eq!(find.current, 0);
        find.prev();
        assert_eq!(find.current, 2);
        find.next();
        assert_eq!(find.current, 0);
    }

    #[test]
    fn replace_current_and_replace_all_update_text() {
        let mut text = String::from("replicas: 1\nmax: 1\n");
        let mut find = FindState {
            query: "1".into(),
            replace: "3".into(),
            ..Default::default()
        };
        find.sync(&text, None);
        assert!(find.replace_current(&mut text));
        assert_eq!(text, "replicas: 3\nmax: 1\n");

        find.query = "3".into();
        find.replace = "5".into();
        find.sync(&text, None);
        assert_eq!(find.replace_all(&mut text), 1);
        assert_eq!(text, "replicas: 5\nmax: 1\n");
    }

    #[test]
    fn replace_all_supports_regex_capture_groups() {
        let mut text = String::from("port: 80\nport: 443\n");
        let mut find = FindState {
            query: r"port: (\d+)".into(),
            replace: "containerPort: $1".into(),
            regex: true,
            ..Default::default()
        };
        find.sync(&text, None);
        assert_eq!(find.replace_all(&mut text), 2);
        assert_eq!(text, "containerPort: 80\ncontainerPort: 443\n");
    }
}
