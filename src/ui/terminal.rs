//! Renders a vt100 screen and turns keyboard input into terminal bytes.

use eframe::egui::{
    self, Color32, FontId, Key, Modifiers, Rect, Sense, Stroke, TextFormat, pos2, text::LayoutJob, vec2,
};

use crate::term::TermSession;
use crate::theme::Palette;

/// Per-widget view state: how far the user scrolled back into history.
#[derive(Default)]
pub struct TermView {
    pub scrollback: usize,
    /// Scrolling smaller than a line, kept until it adds up to one: a trackpad sends many small
    /// deltas, each of which would otherwise round down to nothing.
    scroll_rest: f32,
}

pub fn show(ui: &mut egui::Ui, session: &TermSession, view: &mut TermView, palette: &Palette, font_size: f32) {
    let font = crate::theme::terminal_font(font_size);
    let (char_w, row_h) = ui.ctx().fonts_mut(|f| (f.glyph_width(&font, 'M'), f.row_height(&font)));

    let available = ui.available_size();
    let (rect, _) = ui.allocate_exact_size(available, Sense::hover());
    // A stable id keeps keyboard focus across frames.
    let id = egui::Id::unique(("terminal", session as *const TermSession as usize));
    let response = ui.interact(rect, id, Sense::click_and_drag() | Sense::FOCUSABLE);
    if response.clicked() || response.drag_started() {
        response.request_focus();
    }
    // Keep Tab, arrows and Escape inside the terminal instead of moving egui focus.
    ui.memory_mut(|m| {
        m.set_focus_lock_filter(
            id,
            egui::EventFilter {
                tab: true,
                horizontal_arrows: true,
                vertical_arrows: true,
                escape: true,
            },
        )
    });

    // Bounded above too: every cell of the screen and its scrollback is kept in memory.
    let cols = ((rect.width() - 8.0) / char_w).floor().clamp(10.0, 1000.0) as u16;
    let rows = ((rect.height() - 8.0) / row_h).floor().clamp(3.0, 500.0) as u16;
    session.resize(rows, cols);

    let focused = response.has_focus();
    if focused {
        handle_input(ui, session, view);
    }
    if response.hovered() {
        let scroll = ui.input(|i| i.smooth_scroll_delta.y);
        if scroll != 0.0 {
            view.scroll_rest += scroll;
            let lines = (view.scroll_rest / row_h).trunc();
            view.scroll_rest -= lines * row_h;
            view.scrollback = (view.scrollback as i64 + lines as i64).max(0) as usize;
        }
    }

    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 4.0, palette.terminal_bg);
    if focused {
        painter.rect_stroke(
            rect,
            4.0,
            Stroke::new(1.0, palette.accent.gamma_multiply(0.6)),
            egui::StrokeKind::Inside,
        );
    }

    session.look();
    let mut parser = session.parser.lock().unwrap();
    parser.screen_mut().set_scrollback(view.scrollback);
    // vt100 clamps the offset to the history it has; read it back so scrolling stops at the top.
    view.scrollback = parser.screen().scrollback();
    let screen = parser.screen();
    let origin = rect.min + vec2(4.0, 4.0);
    let (screen_rows, screen_cols) = screen.size();

    for row in 0..screen_rows.get() {
        let y = origin.y + f32::from(row) * row_h;
        let mut job = LayoutJob::default();
        let mut col = 0;
        while col < screen_cols.get() {
            let Some(cell) = screen.cell(row, col) else { break };
            if cell.is_wide_continuation() {
                col += 1;
                continue;
            }
            let (mut fg, mut bg) = (to_color(cell.fgcolor(), palette), to_color(cell.bgcolor(), palette));
            if cell.inverse() {
                std::mem::swap(&mut fg, &mut bg);
                fg = fg.or(Some(palette.terminal_bg));
                bg = bg.or(Some(palette.terminal_fg));
            }
            let mut fg = fg.unwrap_or(palette.terminal_fg);
            if cell.bold()
                && matches!(cell.fgcolor(), vt100::Color::Idx(i) if i < 8)
                && let vt100::Color::Idx(i) = cell.fgcolor()
            {
                fg = palette.ansi[usize::from(i) + 8];
            }
            if cell.dim() {
                fg = fg.gamma_multiply(0.6);
            }
            let width = if cell.is_wide() { 2.0 } else { 1.0 };
            if let Some(bg) = bg {
                let x = origin.x + f32::from(col) * char_w;
                painter.rect_filled(Rect::from_min_size(pos2(x, y), vec2(char_w * width, row_h)), 0.0, bg);
            }
            let text = if cell.has_contents() { cell.contents() } else { " " };
            let format = TextFormat {
                font_id: font.clone(),
                color: fg,
                italics: cell.italic(),
                underline: if cell.underline() {
                    Stroke::new(1.0, fg)
                } else {
                    Stroke::NONE
                },
                ..Default::default()
            };
            job.append(text, 0.0, format);
            col += 1;
        }
        let galley = ui.ctx().fonts_mut(|f| f.layout_job(job));
        painter.galley(pos2(origin.x, y), galley, palette.terminal_fg);
    }

    if view.scrollback == 0 && !screen.hide_cursor() {
        let (crow, ccol) = screen.cursor_position();
        let cursor = Rect::from_min_size(
            pos2(origin.x + f32::from(ccol) * char_w, origin.y + f32::from(crow) * row_h),
            vec2(char_w, row_h),
        );
        if focused {
            painter.rect_filled(cursor, 0.0, palette.terminal_fg.gamma_multiply(0.7));
        } else {
            painter.rect_stroke(
                cursor,
                0.0,
                Stroke::new(1.0, palette.terminal_fg.gamma_multiply(0.6)),
                egui::StrokeKind::Inside,
            );
        }
    }
    if view.scrollback > 0 {
        let label = format!("{} lines back — scroll down to return", view.scrollback);
        painter.text(
            rect.right_top() + vec2(-8.0, 6.0),
            egui::Align2::RIGHT_TOP,
            label,
            FontId::proportional(11.0),
            palette.muted,
        );
    }
}

fn handle_input(ui: &egui::Ui, session: &TermSession, view: &mut TermView) {
    let (app_cursor, bracketed) = {
        let parser = session.parser.lock().unwrap();
        (parser.screen().application_cursor(), parser.screen().bracketed_paste())
    };
    let (events, shift) = ui.input(|i| (i.events.clone(), i.modifiers.shift));
    let mut out: Vec<u8> = Vec::new();
    for event in events {
        match event {
            egui::Event::Text(text) => out.extend(text.as_bytes()),
            egui::Event::Paste(text) => {
                if bracketed {
                    out.extend(b"\x1b[200~");
                    out.extend(text.as_bytes());
                    out.extend(b"\x1b[201~");
                } else {
                    out.extend(text.replace('\n', "\r").as_bytes());
                }
            }
            // egui turns Ctrl+C / Ctrl+X into clipboard events; in a terminal they are signals. Not
            // on macOS, where those events come from Cmd+C / Cmd+X (Ctrl+C arrives as a key and is
            // handled below), and not with Shift, the terminals' own copy shortcut: interrupting
            // what runs in the shell is not what someone reaching for "copy" wants.
            egui::Event::Copy if !cfg!(target_os = "macos") && !shift => out.push(0x03),
            egui::Event::Cut if !cfg!(target_os = "macos") && !shift => out.push(0x18),
            egui::Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } => {
                if let Some(bytes) = key_bytes(key, modifiers, app_cursor) {
                    out.extend(bytes);
                }
            }
            _ => {}
        }
    }
    if !out.is_empty() {
        view.scrollback = 0;
        session.write(&out);
    }
}

fn key_bytes(key: Key, m: Modifiers, app_cursor: bool) -> Option<Vec<u8>> {
    let arrow = |c: u8| {
        if m.ctrl {
            vec![0x1b, b'[', b'1', b';', b'5', c]
        } else if app_cursor {
            vec![0x1b, b'O', c]
        } else {
            vec![0x1b, b'[', c]
        }
    };
    let bytes = match key {
        Key::Enter => vec![b'\r'],
        Key::Backspace => {
            if m.alt {
                vec![0x1b, 0x7f]
            } else {
                vec![0x7f]
            }
        }
        Key::Tab => {
            if m.shift {
                b"\x1b[Z".to_vec()
            } else {
                vec![b'\t']
            }
        }
        Key::Escape => vec![0x1b],
        Key::ArrowUp => arrow(b'A'),
        Key::ArrowDown => arrow(b'B'),
        Key::ArrowRight => arrow(b'C'),
        Key::ArrowLeft => arrow(b'D'),
        // Like the arrows, Home and End follow the application cursor mode that full-screen
        // programs switch on: xterm's terminfo (TERM is xterm-256color) promises ESC O H / ESC O F.
        Key::Home if app_cursor => b"\x1bOH".to_vec(),
        Key::End if app_cursor => b"\x1bOF".to_vec(),
        Key::Home => b"\x1b[H".to_vec(),
        Key::End => b"\x1b[F".to_vec(),
        Key::PageUp => b"\x1b[5~".to_vec(),
        Key::PageDown => b"\x1b[6~".to_vec(),
        Key::Delete => b"\x1b[3~".to_vec(),
        Key::Insert => b"\x1b[2~".to_vec(),
        Key::F1 => b"\x1bOP".to_vec(),
        Key::F2 => b"\x1bOQ".to_vec(),
        Key::F3 => b"\x1bOR".to_vec(),
        Key::F4 => b"\x1bOS".to_vec(),
        Key::F5 => b"\x1b[15~".to_vec(),
        Key::F6 => b"\x1b[17~".to_vec(),
        Key::F7 => b"\x1b[18~".to_vec(),
        Key::F8 => b"\x1b[19~".to_vec(),
        Key::F9 => b"\x1b[20~".to_vec(),
        Key::F10 => b"\x1b[21~".to_vec(),
        Key::F11 => b"\x1b[23~".to_vec(),
        Key::F12 => b"\x1b[24~".to_vec(),
        _ if m.ctrl && !m.shift => {
            // Ctrl+letter produces the matching control byte; egui sends no Text event for it.
            let name = key.name();
            let c = name.chars().next()?;
            if name.len() == 1 && c.is_ascii_alphabetic() {
                vec![(c.to_ascii_uppercase() as u8) & 0x1f]
            } else {
                match key {
                    Key::OpenBracket => vec![0x1b],
                    Key::Backslash => vec![0x1c],
                    Key::CloseBracket => vec![0x1d],
                    Key::Space => vec![0x00],
                    _ => return None,
                }
            }
        }
        _ if m.alt && !m.ctrl => {
            let name = key.name();
            let c = name.chars().next()?;
            if name.len() == 1 && c.is_ascii_alphanumeric() {
                let c = if m.shift {
                    c.to_ascii_uppercase()
                } else {
                    c.to_ascii_lowercase()
                };
                vec![0x1b, c as u8]
            } else {
                return None;
            }
        }
        _ => return None,
    };
    Some(bytes)
}

/// Colours 0-15 come from the theme, like a VS Code terminal; 16-255 are the fixed xterm cube.
fn to_color(color: vt100::Color, palette: &Palette) -> Option<Color32> {
    match color {
        vt100::Color::Default => None,
        vt100::Color::Idx(i) if i < 16 => Some(palette.ansi[usize::from(i)]),
        vt100::Color::Idx(i) => Some(xterm_color(i)),
        vt100::Color::Rgb(r, g, b) => Some(Color32::from_rgb(r, g, b)),
    }
}

/// The fixed part of the xterm 256-colour palette: the 6x6x6 cube and the grey ramp.
fn xterm_color(i: u8) -> Color32 {
    match i {
        16..=231 => {
            let n = i - 16;
            let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            Color32::from_rgb(level(n / 36), level((n / 6) % 6), level(n % 6))
        }
        _ => {
            let v = 8 + i.saturating_sub(232) * 10;
            Color32::from_rgb(v, v, v)
        }
    }
}
