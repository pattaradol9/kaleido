//! Views. Each one draws from state and reports what the user asked for as [`crate::app::Action`]s.

pub mod about;
pub mod catalog;
pub mod changelog;
pub mod charts;
pub mod chat;
pub mod cluster;
pub mod config_form;
pub mod configure;
pub mod create;
pub mod details;
pub mod dock;
pub mod flow;
pub mod glyph;
pub mod helm;
pub mod istio;
pub mod istio_dashboard;
pub mod list;
pub mod loadtest;
pub mod network;
pub mod overview;
pub mod palette;
pub mod prefs;
pub mod probes;
pub mod security;
mod selection;
pub mod service_map;
pub mod terminal;
pub mod titlebar;
pub mod toast;
pub mod wizard;
pub mod yaml;

use eframe::egui::{self, Color32, Margin, RichText, Stroke};

pub use glyph::Icon;

use crate::theme::Palette;
use crate::theme::Weight as _;

/// Spacing scale in logical points. Margins, gaps and padding all come from this scale, so
/// screens line up with each other; avoid one-off numbers.
#[cfg(test)]
mod design_rules;

pub mod space {
    /// Hairline gaps between tightly stacked lines.
    pub const XXS: f32 = 2.0;
    pub const XS: f32 = 4.0;
    pub const S: f32 = 8.0;
    pub const M: f32 = 12.0;
    pub const L: f32 = 16.0;
    pub const XL: f32 = 24.0;
    pub const XXL: f32 = 32.0;
}

/// Padding on the edges of a surface. Every surface takes one of these, so a page, a drawer and a
/// dialog each start their content the same distance in from their own border.
pub mod pad {
    /// A page body: the cluster pages, Preferences and the catalog all use [`PAGE_X`] and
    /// [`PAGE_Y`], through [`super::page_frame`].
    pub const PAGE_X: f32 = super::space::XL;
    pub const PAGE_Y: f32 = super::space::L;
    /// A side panel, a drawer body or a dialog body.
    pub const PANEL: f32 = super::space::L;
    /// The distance between a scroll bar and the border of the box it sits in.
    pub const SCROLL: f32 = super::space::XXS;
}

/// The type scale, in points. Every text run in the interface takes one of these sizes, so
/// captions, body copy, titles and figures line up across pages instead of drifting a point at a
/// time. Reading surfaces may run a step larger, with their own line height (see [`crate::ui::chat`]).
pub mod text {
    /// Captions, table headers, badges and metadata: the smallest text the app shows.
    pub const XS: f32 = 11.0;
    /// Secondary copy: hints, muted detail and monospace values.
    pub const S: f32 = 12.0;
    /// Body: labels, controls, table cells and menu rows.
    pub const M: f32 = 13.0;
    /// Top-level cluster navigation. Nested entries use M.
    pub const NAV: f32 = 13.5;
    /// A card's own title, and the name of the thing a drawer is about.
    pub const L: f32 = 15.0;
    /// A dialog's title.
    pub const XL: f32 = 17.0;
    /// A page's title, and an empty state's.
    pub const XXL: f32 = 20.0;
    /// A figure the eye should land on: stat values and percentages.
    pub const DISPLAY: f32 = 24.0;
    /// Letter spacing of the small uppercase captions, in points.
    pub const CAPTION_SPACING: f32 = 0.6;
}

/// Corner radii. Generous, so controls and cards read as soft shapes rather than boxes.
pub mod radius {
    /// Tags, chips and small marks.
    pub const S: u8 = 6;
    /// Buttons, fields, rows and menu items.
    pub const M: u8 = 8;
    /// Cards and menus.
    pub const L: u8 = 12;
    /// Windows and dialogs.
    pub const XL: u8 = 14;
}

/// Fixed heights of bars, controls and rows.
pub mod size {
    /// Buttons, text fields and pickers.
    pub const CONTROL: f32 = 28.0;
    /// Small buttons inside rows and cards.
    pub const CONTROL_S: f32 = 22.0;
    /// The window's titlebar.
    pub const TITLE_BAR: f32 = 36.0;
    pub const DOCK_TAB_ROW: f32 = 32.0;
    pub const TOP_BAR: f32 = 48.0;
    pub const STATUS_BAR: f32 = 24.0;
    pub const NAV_ROW: f32 = 28.0;
    pub const TABLE_HEADER: f32 = 28.0;
    pub const TABLE_ROW: f32 = 30.0;
    /// A menu row, and a row in a select's list.
    pub const MENU_ROW: f32 = 30.0;
    /// An app icon in the picker.
    pub const APP_ICON: f32 = 52.0;
    /// A picture in the hotbar: the logo and each cluster's avatar.
    pub const HOTBAR_ICON: f32 = 36.0;
}

/// Widths shared by the same kind of thing wherever it appears.
pub mod width {
    /// Initial navigation width before the cluster sidebar has been resized.
    pub const SIDE_PANEL: f32 = 248.0;
    /// How narrow a side panel may be dragged.
    pub const SIDE_PANEL_MIN: f32 = 208.0;
    /// How wide a side panel may be, as a share of the window.
    pub const SIDE_PANEL_SHARE: f32 = 0.3;
    /// The hotbar down the far left.
    pub const HOTBAR: f32 = 64.0;
    /// A dialog whose content is a short message or a small form.
    pub const DIALOG: f32 = 460.0;
    /// A dialog that shows a form beside a preview.
    pub const DIALOG_WIDE: f32 = 680.0;
    /// The widest a dialog grows when it shows navigation, a form and a preview side by side.
    pub const DIALOG_XL: f32 = 1360.0;
    /// The navigation column down the left of such a dialog.
    pub const DIALOG_NAV: f32 = 176.0;
    /// A search field in a top bar.
    pub const SEARCH: f32 = 240.0;
    /// The search field under a page's header, wide enough to read a long name.
    pub const PAGE_SEARCH: f32 = 360.0;
    /// The minimum width of the search field and namespace picker when a narrow top bar splits them.
    pub const SEARCH_NARROW_MIN: f32 = 100.0;
    /// Maximum width of the log search field.
    pub const LOG_SEARCH: f32 = 340.0;
    /// The namespace picker in the cluster top bar.
    pub const NAMESPACE_PICKER: f32 = 280.0;
    /// The namespace picker when the cluster top bar is narrow.
    pub const NAMESPACE_PICKER_NARROW: f32 = 220.0;
    /// Maximum width of the pod or container picker in a log tab.
    pub const LOG_SOURCE_PICKER: f32 = 240.0;
}

/// A [`Margin`] with the same value on every side, from the [`space`] scale.
pub fn margin(all: f32) -> Margin {
    Margin::same(all as i8)
}

/// The distance between a scroll bar and the border of the box it sits in. It is the same for every
/// scroll bar in the app, so they all line up the same way.
pub const SCROLL_GAP: f32 = pad::SCROLL;

/// A scroll area whose bar sits [`SCROLL_GAP`] inside the right border of the box it is drawn in.
///
/// `edge` is how far the area's own right edge is from that border: `0` when the area fills the box
/// (a drawer, a list's own frame), or the box's inner margin when the area sits inside a padded box
/// (a page, a dialog). `area` says what scrolls, and `add` receives it with the margin applied.
pub fn scroll_within<R>(
    ui: &mut egui::Ui,
    edge: f32,
    area: egui::ScrollArea,
    add: impl FnOnce(egui::ScrollArea, &mut egui::Ui) -> egui::containers::scroll_area::ScrollAreaOutput<R>,
) -> egui::containers::scroll_area::ScrollAreaOutput<R> {
    let area = area.auto_shrink([false, false]);
    if edge > SCROLL_GAP {
        // The area reaches into the padding, so the bar lands on the gap. Its content is pushed back
        // by the same amount, so the content sits where it would without the reach.
        let inset = edge - SCROLL_GAP;
        let own = ui.available_rect_before_wrap();
        let mut reach = own;
        reach.max.x += inset;
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(reach));
        let area = area.content_margin(Margin {
            right: inset as i8,
            ..Margin::ZERO
        });
        let out = add(area, &mut child);
        // The parent moves on by what the area took, at its own width: a panel that sized itself to
        // what its content took would grow by `inset` every frame, and whatever comes after the area
        // (a footer, say) must follow it rather than sit below the whole space.
        let used = child.min_rect();
        let bottom = used.max.y.max(own.min.y);
        ui.advance_cursor_after_rect(egui::Rect::from_min_max(own.min, egui::pos2(own.max.x, bottom)));
        out
    } else {
        // The area fills the box, so the bar is moved in from its edge by the gap.
        ui.scope(|ui| {
            ui.style_mut().spacing.scroll.bar_outer_margin = SCROLL_GAP - edge;
            add(area, ui)
        })
        .inner
    }
}

/// A vertical scroll area for a page or panel with `edge` points of padding on its right; see
/// [`scroll_within`].
pub fn scroll_to_edge<R>(
    ui: &mut egui::Ui,
    edge: f32,
    add: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::containers::scroll_area::ScrollAreaOutput<R> {
    scroll_within(ui, edge, egui::ScrollArea::vertical(), |area, ui| area.show(ui, add))
}

/// A [`Margin`] with separate horizontal and vertical values, from the [`space`] scale.
pub fn margin_xy(x: f32, y: f32) -> Margin {
    Margin::symmetric(x as i8, y as i8)
}

/// The app logo, in the icon style chosen in Preferences.
pub fn logo(ctx: &egui::Context) -> egui::TextureHandle {
    app_icon_texture(ctx, crate::app_icon::selected(ctx))
}

/// An app icon style as a texture, decoded once and kept in egui's memory.
fn app_icon_texture(ctx: &egui::Context, style: &crate::app_icon::AppIcon) -> egui::TextureHandle {
    let id = egui::Id::unique(("kaleido-app-icon-texture", style.id));
    if let Some(texture) = ctx.data(|d| d.get_temp::<egui::TextureHandle>(id)) {
        return texture;
    }
    let icon = eframe::icon_data::from_png_bytes(style.logo).expect("the bundled logo is a valid PNG");
    let image = egui::ColorImage::from_rgba_unmultiplied([icon.width as usize, icon.height as usize], &icon.rgba);
    // Mipmaps keep the logo smooth when drawn far below its 128px size.
    let options = egui::TextureOptions {
        mipmap_mode: Some(egui::TextureFilter::Linear),
        ..egui::TextureOptions::LINEAR
    };
    let texture = ctx.load_texture(format!("kaleido-app-icon-{}", style.id), image, options);
    ctx.data_mut(|d| d.insert_temp(id, texture.clone()));
    texture
}

/// One app icon style in the picker: its tile over its name, ringed in the accent when chosen.
pub fn app_icon_choice(
    ui: &mut egui::Ui,
    style: &crate::app_icon::AppIcon,
    selected: bool,
    p: &Palette,
) -> egui::Response {
    let label_height = text::S + space::L;
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(size::APP_ICON + space::L, size::APP_ICON + label_height),
        egui::Sense::click(),
    );
    let name = format!("{} app icon", style.name);
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, selected, &name));
    // Clear of the ring above, which reaches 5 points out.
    let tile = egui::Rect::from_min_size(
        egui::pos2(rect.center().x - size::APP_ICON / 2.0, rect.top() + space::XS),
        egui::Vec2::splat(size::APP_ICON),
    );
    egui::Image::new(&app_icon_texture(ui.ctx(), style)).paint_at(ui, tile);
    let stroke = if selected {
        Some(Stroke::new(2.0, p.accent))
    } else if response.hovered() || response.has_focus() {
        Some(Stroke::new(1.0, p.text.gamma_multiply(0.6)))
    } else {
        None
    };
    if let Some(stroke) = stroke {
        ui.painter()
            .rect_stroke(tile.expand(3.0), radius::L, stroke, egui::StrokeKind::Outside);
    }
    ui.painter().text(
        egui::pos2(rect.center().x, tile.bottom() + space::S),
        egui::Align2::CENTER_TOP,
        style.name,
        egui::FontId::proportional(text::S),
        if selected { p.text } else { p.muted },
    );
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn copied_id() -> egui::Id {
    egui::Id::unique("kaleido-copied-toasts")
}

/// Puts `text` on the clipboard and says so in a toast, "Copied {what}". Any widget can call it: the
/// toast is queued on the context and picked up by [`take_copied`].
pub fn copy(ctx: &egui::Context, text: impl Into<String>, what: &str) {
    ctx.copy_text(text.into());
    ctx.data_mut(|d| {
        d.get_temp_mut_or_default::<Vec<String>>(copied_id())
            .push(format!("Copied {what}"))
    });
}

/// The toasts queued by [`copy`] since the last call.
pub fn take_copied(ctx: &egui::Context) -> Vec<String> {
    ctx.data_mut(|d| d.remove_temp::<Vec<String>>(copied_id()))
        .unwrap_or_default()
}

/// A shell command in a dark box, selectable, with a button that copies it.
pub fn command_block(ui: &mut egui::Ui, command: &str, p: &Palette) {
    egui::Frame::new()
        .fill(p.terminal_bg)
        .corner_radius(6)
        .inner_margin(margin_xy(space::M, space::S))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let copy_width = size::CONTROL_S + space::S;
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width() - copy_width, size::CONTROL_S),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.add(
                            egui::Label::new(RichText::new(command).monospace().color(p.text))
                                .wrap()
                                .selectable(true),
                        );
                    },
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if icon_button(ui, Icon::Copy, "Copy command", p).clicked() {
                        copy(ui.ctx(), command, "command");
                    }
                });
            });
        });
}

/// A small filled circle used for status, like Lens' status dots.
pub fn dot(ui: &mut egui::Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), 4.0, color);
}

/// A rounded label chip, used for labels, annotations and conditions. Clicking copies the text.
///
/// It is a single sized widget rather than a `Frame`, because egui only wraps widgets whose size is
/// known before placement. Very long values are shortened; hovering shows the full text.
pub fn chip(ui: &mut egui::Ui, text: &str, color: Color32) -> egui::Response {
    const MAX: usize = 64;
    let long = text.chars().count() > MAX;
    let short: String = if long {
        format!("{}…", text.chars().take(MAX).collect::<String>())
    } else {
        text.to_string()
    };
    // One line, cut with an ellipsis at the row's full width, so a long chip never widens its card.
    let mut job = egui::text::LayoutJob::simple_singleline(short, egui::FontId::proportional(12.0), color);
    job.wrap.max_width = (ui.max_rect().width() - 14.0).max(40.0);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    let galley = ui.painter().layout_job(job);
    let long = long || galley.elided;
    let (rect, response) = ui.allocate_exact_size(galley.size() + egui::vec2(14.0, 6.0), egui::Sense::click());
    // A chip is a button that copies its text, so it is announced by the text it shows.
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, text));
    let fill = if response.hovered() {
        color.gamma_multiply(0.28)
    } else {
        color.gamma_multiply(0.14)
    };
    ui.painter().rect(
        rect,
        radius::S,
        fill,
        Stroke::new(1.0, color.gamma_multiply(0.4)),
        egui::StrokeKind::Inside,
    );
    ui.painter().galley(rect.min + egui::vec2(7.0, 3.0), galley, color);
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    let response = if long {
        response.on_hover_text(text)
    } else {
        response.on_hover_text("Click to copy")
    };
    if response.clicked() {
        copy(ui.ctx(), text, "to clipboard");
    }
    response
}

/// A left-to-right row that wraps at the visible right edge. Plain `horizontal_wrapped` never wraps
/// inside a Grid cell, because the cell's width comes from its own content.
pub fn wrap_row(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    let width = (ui.clip_rect().right() - ui.cursor().left() - 8.0)
        .min(ui.available_width())
        .max(120.0);
    ui.vertical(|ui| {
        ui.set_max_width(width);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(space::XS, space::XS);
            add(ui);
        });
    });
}

pub fn chips<'a>(ui: &mut egui::Ui, items: impl IntoIterator<Item = &'a str>, color: Color32) {
    wrap_row(ui, |ui| {
        for item in items {
            chip(ui, item, color);
        }
    });
}

/// A [`chip`] with a trailing × that removes its item on click. Unlike `chip`, the whole chip is
/// one remove button — announced as "Remove …" — so a selected value and its dismissal stay
/// together instead of pairing a chip with a separate close box.
pub fn remove_chip(ui: &mut egui::Ui, text: &str, color: Color32) -> bool {
    const MAX: usize = 64;
    const CLOSE_ZONE: f32 = 16.0;
    let long = text.chars().count() > MAX;
    let short: String = if long {
        format!("{}…", text.chars().take(MAX).collect::<String>())
    } else {
        text.to_string()
    };
    let mut job = egui::text::LayoutJob::simple_singleline(short, egui::FontId::proportional(12.0), color);
    job.wrap.max_width = (ui.max_rect().width() - 40.0).max(40.0);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    let galley = ui.painter().layout_job(job);
    let (rect, response) = ui.allocate_exact_size(
        galley.size() + egui::vec2(7.0 + CLOSE_ZONE + 6.0, 6.0),
        egui::Sense::click(),
    );
    // One remove button, not a copy chip with a close box bolted on.
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("Remove {text}")));
    let fill = if response.hovered() {
        color.gamma_multiply(0.28)
    } else {
        color.gamma_multiply(0.14)
    };
    ui.painter().rect(
        rect,
        radius::S,
        fill,
        Stroke::new(1.0, color.gamma_multiply(0.4)),
        egui::StrokeKind::Inside,
    );
    ui.painter().galley(rect.min + egui::vec2(7.0, 3.0), galley, color);
    Icon::Close.paint(
        ui.painter(),
        egui::pos2(rect.right() - 6.0 - CLOSE_ZONE / 2.0, rect.center().y),
        glyph::SIZE_S,
        color,
    );
    pointer(response)
        .on_hover_text(if long {
            text.to_owned()
        } else {
            format!("Click to remove {text}")
        })
        .clicked()
}

/// Section heading: small uppercase label over a hairline, as in VS Code's side panels.
pub fn section(ui: &mut egui::Ui, title: &str, p: &Palette) {
    ui.add_space(space::L);
    caption(ui, title, p);
    let rect = ui.available_rect_before_wrap();
    ui.painter()
        .hline(rect.x_range(), rect.top() + 3.0, Stroke::new(1.0, p.border));
    ui.add_space(space::M);
}

/// A small uppercase caption over a group of settings, a table's header or a drawer section. It is
/// the only style the app uses for one, so every group reads at the same weight and size.
pub fn caption(ui: &mut egui::Ui, text: &str, p: &Palette) {
    ui.label(
        RichText::new(text.to_uppercase())
            .size(text::XS)
            .semibold()
            .extra_letter_spacing(text::CAPTION_SPACING)
            .color(p.muted),
    );
}

/// The frame of a page body: the padding is [`pad::PAGE_X`] by [`pad::PAGE_Y`] wherever a page is
/// drawn, so the cluster pages, the catalog and Preferences all start their content in the same
/// place. `p.bg` is the page's own colour.
pub fn page_frame(p: &Palette) -> egui::Frame {
    egui::Frame::new()
        .fill(p.bg)
        .inner_margin(margin_xy(pad::PAGE_X, pad::PAGE_Y))
}

/// The frame of a side panel: a sidebar, a nav or the hotbar. The vertical padding is [`pad::PANEL`]
/// at the top and [`space::S`] at the bottom, which leaves the last row off the window's edge.
pub fn side_panel_frame(_p: &Palette, fill: Color32) -> egui::Frame {
    egui::Frame::new().fill(fill).inner_margin(Margin {
        left: space::M as i8,
        right: space::M as i8,
        top: pad::PANEL as i8,
        bottom: space::S as i8,
    })
}

/// Preferences follows the cluster panel's saved width without changing it.
fn navigation_panel(root: &mut egui::Ui, p: &Palette, resizable: bool, add: impl FnOnce(&mut egui::Ui)) {
    const SIDEBAR: &str = "cluster-sidebar";
    let max = (root.available_width() * width::SIDE_PANEL_SHARE).clamp(width::SIDE_PANEL_MIN, 360.0);
    let panel = if resizable {
        egui::Panel::left(SIDEBAR)
            .resizable(true)
            .default_size(width::SIDE_PANEL.min(max))
            .size_range(width::SIDE_PANEL_MIN..=max)
    } else {
        // egui keys PanelState by the parent Ui and the panel's salt.
        let id = root.scope_id().with(SIDEBAR);
        let saved =
            egui::containers::panel::PanelState::load(root.ctx(), id).map_or(width::SIDE_PANEL, |state| state.size().x);
        egui::Panel::left("prefs-nav")
            .exact_size(saved.clamp(width::SIDE_PANEL_MIN, max))
            .resizable(false)
    };
    // Paint the divider inside both panels. egui's separator reserves an extra outer margin.
    let frame = side_panel_frame(p, p.sidebar);
    panel.show_separator_line(false).frame(frame).show(root, |ui| {
        let rect = ui.max_rect() + frame.inner_margin;
        ui.ctx()
            .layer_painter(ui.layer_id())
            .vline(rect.right() - 0.5, rect.y_range(), Stroke::new(1.0, p.border));
        add(ui);
    });
}

/// Width of the label column in key/value rows.
const KEY_WIDTH: f32 = 132.0;

/// A block of key/value rows.
pub fn rows(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = space::S;
        add(ui);
    });
}

/// Rows inside a card: key/value rows split by hairlines, so a long run of them stays easy to scan.
pub fn card_rows(ui: &mut egui::Ui, p: &Palette, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(p.tint(p.text, p.panel, 0.03))
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(radius::L)
        .inner_margin(margin_xy(space::L, space::XS))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                ui.data_mut(|d| d.insert_temp(ui.scope_id().with("divided"), true));
                add(ui);
                ui.add_space(ROW_PAD);
            });
        });
}

/// The hairline between two rows of a [`card_rows`] card, with the padding on both sides of it.
/// Nothing is drawn above the first row, or outside a card.
pub fn row_break(ui: &mut egui::Ui, p: &Palette) {
    let divided = ui
        .data(|d| d.get_temp::<bool>(ui.scope_id().with("divided")))
        .unwrap_or(false);
    if divided && ui.min_rect().height() > 0.0 {
        ui.add_space(ROW_PAD);
        let r = ui.available_rect_before_wrap();
        ui.painter()
            .hline(r.x_range(), r.top(), Stroke::new(1.0, p.border.gamma_multiply(0.7)));
        ui.add_space(ROW_PAD);
    } else if divided {
        ui.add_space(ROW_PAD);
    }
}

/// Padding above and below each row of a card.
const ROW_PAD: f32 = space::S;

/// One key/value row with the key top-aligned in a fixed column, so multi-line values read well.
pub fn kv_row(ui: &mut egui::Ui, key: impl Into<String>, p: &Palette, value: impl FnOnce(&mut egui::Ui)) {
    row_break(ui, p);
    ui.horizontal_top(|ui| {
        ui.allocate_ui_with_layout(
            egui::vec2(KEY_WIDTH, 18.0),
            egui::Layout::left_to_right(egui::Align::Min),
            |ui| {
                ui.set_width(KEY_WIDTH);
                ui.label(RichText::new(key.into()).color(p.muted));
            },
        );
        ui.vertical(|ui| {
            ui.set_max_width(ui.available_width());
            value(ui);
        });
    });
}

pub fn kv(ui: &mut egui::Ui, key: &str, value: impl Into<egui::WidgetText>, p: &Palette) {
    kv_row(ui, key, p, |ui| {
        ui.add(egui::Label::new(value).wrap().selectable(true));
    });
}

/// A horizontal usage bar with a caption, used on overview cards.
pub fn bar(ui: &mut egui::Ui, fraction: f32, color: Color32, p: &Palette) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 8.0), egui::Sense::hover());
    ui.painter().rect_filled(rect, 4.0, p.border);
    let mut filled = rect;
    filled.set_width(rect.width() * fraction.clamp(0.0, 1.0));
    ui.painter().rect_filled(filled, 4.0, color);
}

pub fn card<R>(ui: &mut egui::Ui, p: &Palette, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    card_frame(p).show(ui, add).inner
}

/// Corner radius of cards.
pub const CARD_RADIUS: u8 = radius::L;

pub fn card_frame(p: &Palette) -> egui::Frame {
    egui::Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CARD_RADIUS)
        .inner_margin(margin(space::L))
        .shadow(p.card_shadow())
}

/// The gap between cards laid out on a page, the same across a row and between rows.
pub const CARD_GAP: f32 = space::M;

/// `n` cards side by side, [`CARD_GAP`] apart. What is inside each column keeps the usual spacing.
pub fn card_columns<R>(ui: &mut egui::Ui, n: usize, add: impl FnOnce(&mut [egui::Ui]) -> R) -> R {
    let inner = ui.spacing().item_spacing.x;
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.x = CARD_GAP;
        ui.columns(n, |cols| {
            for col in cols.iter_mut() {
                col.spacing_mut().item_spacing.x = inner;
            }
            add(cols)
        })
    })
    .inner
}

/// The space between one row of cards and the next: [`CARD_GAP`] in all, counting the item spacing
/// the layout adds by itself.
pub fn card_gap(ui: &mut egui::Ui) {
    ui.add_space((CARD_GAP - ui.spacing().item_spacing.y).max(0.0));
}

/// A status pill: tinted background, coloured dot and text.
pub fn pill(ui: &mut egui::Ui, text: &str, color: Color32, p: &Palette) -> egui::Response {
    let font = egui::FontId::new(12.0, crate::theme::medium());
    let max_text = (ui.available_width() - 26.0).max(24.0);
    let mut shown: String = text.to_string();
    let mut galley = ui.painter().layout_no_wrap(shown.clone(), font.clone(), color);
    // Shorten with an ellipsis rather than overflow a narrow table cell.
    while galley.size().x > max_text && shown.chars().count() > 2 {
        shown.pop();
        while shown.ends_with('…') {
            shown.pop();
        }
        shown.pop();
        shown.push('…');
        galley = ui.painter().layout_no_wrap(shown.clone(), font.clone(), color);
    }
    let truncated = shown != text;
    let size = egui::vec2(galley.size().x + 26.0, 20.0);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::hover());
    let response = if truncated {
        response.on_hover_text(text)
    } else {
        response
    };
    let painter = ui.painter();
    painter.rect_filled(rect, 10.0, p.tint(color, p.bg, 0.16));
    painter.circle_filled(egui::pos2(rect.left() + 10.0, rect.center().y), 3.5, color);
    painter.galley(
        egui::pos2(rect.left() + 18.0, rect.center().y - galley.size().y / 2.0),
        galley,
        color,
    );
    response
}

/// A small square-cornered tag for short values such as conditions.
pub fn tag(ui: &mut egui::Ui, text: &str, color: Color32, p: &Palette) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(
        text.to_string(),
        egui::FontId::new(text::S, crate::theme::medium()),
        color,
    );
    let size = egui::vec2(galley.size().x + 2.0 * space::S, 20.0);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::hover());
    ui.painter().rect_filled(rect, radius::S, p.tint(color, p.card, 0.14));
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, color);
    response
}

/// The rule under a table cell, drawn in the gap between rows and snapped to a pixel center.
/// Each cell clips its painting to its own rectangle and `Painter::with_clip_rect` can only
/// narrow that, so a line on the cell's bottom edge was cut off on rows whose fractional position
/// put it outside the clip. The line goes through the layer's own painter, bound only by the
/// table's clip (`clip`), instead.
fn row_rule(ui: &egui::Ui, clip: egui::Rect, gap: egui::Vec2, stroke: Stroke) {
    let r = ui.max_rect().expand2(gap);
    let y = ui
        .painter()
        .round_to_pixel_center(r.bottom() + 0.5 * ui.spacing().item_spacing.y);
    ui.ctx()
        .layer_painter(ui.layer_id())
        .with_clip_rect(clip)
        .hline(r.x_range(), y, stroke);
}

/// A compact, full-width table for cards and the details drawer: an uppercase header and
/// hairlines between rows, without a scroll area of its own. Each header pairs a title with a
/// width; `None` takes the width the others leave. `cell(ui, row, column)` fills one cell.
pub fn data_table(
    ui: &mut egui::Ui,
    id: &str,
    headers: &[(&str, Option<f32>)],
    rows: usize,
    p: &Palette,
    cell: impl FnMut(&mut egui::Ui, usize, usize),
) {
    data_table_with_selection(ui, id, headers, rows, p, None, cell);
}

pub fn data_table_with_selection(
    ui: &mut egui::Ui,
    id: &str,
    headers: &[(&str, Option<f32>)],
    rows: usize,
    p: &Palette,
    mut select_all: Option<&mut bool>,
    mut cell: impl FnMut(&mut egui::Ui, usize, usize),
) {
    use egui_extras::{Column, TableBuilder};
    let gap = egui::vec2(space::XS, 0.0);
    let hairline = Stroke::new(1.0, p.border.gamma_multiply(0.7));
    let clip = ui.clip_rect();
    ui.scope(|ui| {
        ui.visuals_mut().widgets.noninteractive.bg_stroke = Stroke::NONE;
        // Shrink the fixed columns so the table fits beside a side panel instead of overflowing it.
        let fixed: f32 = headers.iter().filter_map(|(_, w)| *w).sum();
        let has_rest = headers.iter().any(|(_, w)| w.is_none());
        let reserve = if has_rest { 120.0 } else { 0.0 };
        let avail = ui.available_width() - gap.x * 2.0 * headers.len() as f32 - reserve;
        let scale = if fixed > avail && fixed > 0.0 {
            (avail / fixed).max(0.3)
        } else {
            1.0
        };
        let mut table = TableBuilder::new(ui)
            .id_salt(id)
            .vscroll(false)
            .striped(false)
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center));
        for (_, width) in headers {
            table = table.column(match width {
                Some(w) => Column::initial(*w * scale).at_least(40.0).clip(true),
                None => Column::remainder().at_least(120.0).clip(true),
            });
        }
        table
            .header(size::TABLE_HEADER, |mut header| {
                for (index, (title, _)) in headers.iter().enumerate() {
                    header.col(|ui| {
                        row_rule(ui, clip, gap, Stroke::new(1.0, p.border));
                        if index == 0
                            && let Some(checked) = select_all.as_deref_mut()
                        {
                            checkbox_centered(ui, checked, "Select all", p).on_hover_text("Select all");
                            return;
                        }
                        caption(ui, title, p);
                    });
                }
            })
            .body(|body| {
                body.rows(size::TABLE_ROW, rows, |mut row| {
                    let index = row.index();
                    for column in 0..headers.len() {
                        row.col(|ui| {
                            if index + 1 != rows {
                                row_rule(ui, clip, gap, hairline);
                            }
                            cell(ui, index, column);
                        });
                    }
                });
            });
    });
}

/// A label that looks and acts like a link; true when clicked.
pub fn link(ui: &mut egui::Ui, text: &str, p: &Palette) -> bool {
    ui.add(
        egui::Label::new(RichText::new(text).color(p.accent))
            .truncate()
            .sense(egui::Sense::click()),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
    .clicked()
}

/// Reserve the whole control height before laying out the first label. A normal
/// horizontal row starts at the interaction minimum and grows as buttons arrive.
pub fn control_row<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), size::CONTROL),
        egui::Layout::left_to_right(egui::Align::Center),
        add,
    )
    .inner
}

/// A page's row of buttons (Refresh and the like) with the gap that keeps it clear of the content
/// below it. Every page with such a row goes through here, so the gap is the same everywhere.
pub fn toolbar<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let result = control_row(ui, add);
    ui.add_space(space::M);
    result
}

/// A choice between a few options, all in view: the chosen one is filled with the accent colour and
/// marked with a check, the others are plain. Returns the index of the option clicked.
pub fn segmented(ui: &mut egui::Ui, options: &[&str], selected: usize, p: &Palette) -> Option<usize> {
    let mut clicked = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = space::XS;
        for (index, label) in options.iter().enumerate() {
            let chosen = index == selected;
            let (fill, border, ink) = if chosen {
                (p.solid(p.accent, p.on_accent), Color32::TRANSPARENT, p.on_accent)
            } else {
                (p.tint(p.text, p.panel, 0.04), p.border, p.muted)
            };
            let font = egui::FontId::new(text::M, crate::theme::medium());
            let galley = ui.painter().layout_no_wrap((*label).to_string(), font, ink);
            let check = if chosen { glyph::SIZE + space::XS } else { 0.0 };
            let width = galley.size().x + check + 2.0 * space::M;
            let (rect, response) = ui.allocate_exact_size(egui::vec2(width, size::CONTROL_S), egui::Sense::click());
            response.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, chosen, *label));
            let hovered = response.hovered() && !chosen;
            let fill = if hovered { p.tint(p.text, fill, 0.07) } else { fill };
            let ink = if hovered { p.text } else { ink };
            let painter = ui.painter();
            painter.rect(
                rect,
                radius::M,
                fill,
                Stroke::new(1.0, border),
                egui::StrokeKind::Inside,
            );
            let mut x = rect.left() + space::M;
            if chosen {
                let c = egui::pos2(x + glyph::SIZE / 2.0, rect.center().y);
                let tick = [
                    c + egui::vec2(-4.0, 0.5),
                    c + egui::vec2(-1.5, 3.0),
                    c + egui::vec2(4.0, -3.0),
                ];
                painter.add(egui::Shape::line(tick.to_vec(), Stroke::new(1.6, ink)));
                x += glyph::SIZE + space::XS;
            }
            painter.galley(egui::pos2(x, rect.center().y - galley.size().y / 2.0), galley, ink);
            if response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() && !chosen {
                clicked = Some(index);
            }
        }
    });
    clicked
}

/// An underlined tab, used for drawer and page tabs.
pub fn tab(ui: &mut egui::Ui, label: &str, selected: bool, p: &Palette) -> egui::Response {
    let color = if selected { p.text } else { p.muted };
    let family = if selected {
        crate::theme::medium()
    } else {
        egui::FontFamily::Proportional
    };
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), egui::FontId::new(text::M, family), color);
    let size = egui::vec2(galley.size().x + 20.0, 30.0);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, selected, label));
    let color = if response.hovered() && !selected { p.text } else { color };
    let painter = ui.painter();
    painter.galley_with_override_text_color(
        egui::pos2(rect.left() + 10.0, rect.center().y - galley.size().y / 2.0),
        galley,
        color,
    );
    if selected {
        let line = egui::Rect::from_min_max(
            egui::pos2(rect.left() + 6.0, rect.bottom() - 2.0),
            egui::pos2(rect.right() - 6.0, rect.bottom()),
        );
        painter.rect_filled(line, 1.0, p.accent);
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Shared sub-content tab bar: inline minimalist text tabs with no box, pill, or count chip,
/// and a subtle 2px accent indicator directly beneath the active label.
/// Returns the clicked tab index when different from `selected`.
pub fn tab_bar(ui: &mut egui::Ui, tabs: &[&str], selected: usize, p: &Palette) -> Option<usize> {
    let mut clicked = None;
    let row_height = 28.0;

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = space::L;
        for (index, label) in tabs.iter().enumerate() {
            let active = index == selected;
            let family = if active {
                crate::theme::medium()
            } else {
                egui::FontFamily::Proportional
            };
            let galley = ui.painter().layout_no_wrap(
                (*label).to_string(),
                egui::FontId::new(text::M, family),
                if active { p.text } else { p.muted },
            );
            let label_w = galley.size().x;
            let label_h = galley.size().y;
            let (rect, response) = ui.allocate_exact_size(egui::vec2(label_w, row_height), egui::Sense::click());
            response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, active, *label));

            let hovered = response.hovered() && !active;
            let color = if active || hovered { p.text } else { p.muted };
            let painter = ui.painter();
            let text_y = rect.top() + (row_height - label_h) / 2.0 - 2.0;
            painter.galley_with_override_text_color(egui::pos2(rect.left(), text_y), galley, color);

            if active {
                let bar = egui::Rect::from_min_max(
                    egui::pos2(rect.left(), rect.bottom() - 2.0),
                    egui::pos2(rect.right(), rect.bottom()),
                );
                painter.rect_filled(bar, 1.0, p.accent);
            }
            if response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() && !active {
                clicked = Some(index);
            }
        }
    });

    ui.add_space(space::M);
    clicked
}

/// A frameless icon button that lights up on hover.
pub fn icon_button(ui: &mut egui::Ui, icon: Icon, tip: &str, p: &Palette) -> egui::Response {
    icon_button_styled(ui, icon, tip, false, false, p)
}

/// An [`icon_button`] for an action. `danger` turns it red on hover; `opens_menu` keeps it lit while
/// the menu it opens is showing.
pub fn icon_button_styled(
    ui: &mut egui::Ui,
    icon: Icon,
    tip: &str,
    danger: bool,
    opens_menu: bool,
    p: &Palette,
) -> egui::Response {
    // Icon buttons are squares at the control size, the same footprint as a [`Button::square`], so
    // an icon button beside a labelled one lines up with it.
    let (rect, response) = ui.allocate_exact_size(egui::Vec2::splat(size::CONTROL), egui::Sense::click());
    let open = opens_menu && egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&response));
    let lit = response.hovered() || open;
    if lit {
        let fill = if danger {
            p.tint(p.error, p.panel, 0.18)
        } else {
            p.hover()
        };
        ui.painter().rect_filled(rect, radius::M, fill);
    }
    let color = match (lit, danger) {
        (true, true) => p.error,
        (true, false) => p.text,
        (false, _) => p.muted,
    };
    icon.paint(ui.painter(), rect.center(), glyph::SIZE, color);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), tip));
    let response = pointer(response);
    // A menu that is open covers its own tooltip.
    if open { response } else { response.on_hover_text(tip) }
}

/// Size of a [`mini_close`] button.
pub const MINI_CLOSE: f32 = 16.0;

/// A small frameless × for dismissing a chip, toast or search text. True when clicked.
pub fn mini_close(ui: &mut egui::Ui, tip: &str, p: &Palette) -> bool {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(MINI_CLOSE, MINI_CLOSE), egui::Sense::click());
    let color = if response.hovered() { p.text } else { p.muted };
    Icon::Close.paint(ui.painter(), rect.center(), glyph::SIZE_S, color);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), tip));
    pointer(response).on_hover_text(tip).clicked()
}

/// A pointing hand over a clickable control, unless it is disabled.
fn pointer(response: egui::Response) -> egui::Response {
    if response.enabled() {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
}

/// Fill shared by text fields, search boxes and selects.
pub fn field_fill(p: &Palette) -> egui::Color32 {
    p.field()
}

/// A search field `width` wide with a drawn magnifier and a clear button. Returns the text
/// edit's response.
pub fn search_field(ui: &mut egui::Ui, text: &mut String, hint: &str, width: f32, p: &Palette) -> egui::Response {
    search_edit(ui, text, hint, width, p, |edit| edit).0.response.response
}

/// A single-line field `width` wide and [`size::CONTROL`] tall with trailing inline widgets drawn
/// inside the input border (e.g. match-case / whole-word / regex toggles in a VS Code-style find
/// popup). The `trailing` closure runs in a right-to-left layout, so pass items from right to left.
pub fn find_field<R>(
    ui: &mut egui::Ui,
    text: &mut String,
    hint: &str,
    width: f32,
    p: &Palette,
    trailing: impl FnOnce(&mut egui::Ui) -> R,
) -> (egui::Response, R) {
    let inner_h = size::CONTROL - 2.0;
    let frame = egui::Frame::new()
        .fill(field_fill(p))
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(radius::M)
        .inner_margin(margin_xy(space::S, 0.0))
        .show(ui, |ui| {
            ui.set_width((width - 2.0 * space::S - 2.0).max(40.0));
            ui.set_height(inner_h);
            ui.spacing_mut().interact_size.y = inner_h;
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = space::XXS;
                let extra = trailing(ui);
                let text_w = (ui.available_width() - space::XXS).max(40.0);
                let edit = egui::TextEdit::singleline(text)
                    .hint_text(hint)
                    .align(egui::Align2::LEFT_CENTER)
                    .frame(egui::Frame::NONE)
                    .min_size(egui::vec2(0.0, inner_h))
                    .desired_width(text_w)
                    .show(ui);
                (edit.response, extra)
            })
            .inner
        });
    let (response, extra) = frame.inner;
    focus_ring(ui, frame.response.rect, response.response.has_focus());
    (response.response, extra)
}

/// Search and query inputs share the same frame, text alignment and clear-button slot.
fn search_edit(
    ui: &mut egui::Ui,
    text: &mut String,
    hint: &str,
    width: f32,
    p: &Palette,
    configure: impl for<'a> FnOnce(egui::TextEdit<'a>) -> egui::TextEdit<'a>,
) -> (egui::text_edit::TextEditOutput, egui::Rect) {
    let frame = egui::Frame::new()
        .fill(field_fill(p))
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(radius::M)
        .inner_margin(margin_xy(space::M, 0.0))
        .show(ui, |ui| {
            // The frame adds its margin and a 1-point stroke on each side; the whole field must
            // come out exactly `width` wide, or a panel sized to its content grows every frame.
            ui.set_width(width - 2.0 * (space::M) - 2.0);
            ui.set_height(size::CONTROL - 2.0);
            // TextEdit inherits the toolbar's minimum interaction height. Reserve the frame stroke.
            ui.spacing_mut().interact_size.y = size::CONTROL - 2.0;
            // Always magnifier, text, clear button from left to right, also in a right-to-left bar
            // (which `horizontal` would follow), so every search field looks and lays out the same.
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = space::S;
                glyph::show(ui, Icon::Search, 14.0, p.muted);
                // Room for the clear button is kept whether or not it shows. Deciding by the text
                // would decide before the keystroke being typed is applied, and the first letter
                // would push the button past the field's edge for a frame, widening a menu or
                // panel sized to its content.
                let clear = MINI_CLOSE + space::S;
                let edit = configure(
                    egui::TextEdit::singleline(text)
                        .hint_text(hint)
                        .align(egui::Align2::LEFT_CENTER)
                        .frame(egui::Frame::NONE)
                        .min_size(egui::vec2(0.0, size::CONTROL - 2.0))
                        .desired_width((ui.available_width() - clear).max(40.0)),
                )
                .show(ui);
                if text.is_empty() {
                    ui.allocate_exact_size(egui::vec2(MINI_CLOSE, MINI_CLOSE), egui::Sense::hover());
                } else if mini_close(ui, "Clear", p) {
                    text.clear();
                }
                edit
            })
            .inner
        });
    let edit = frame.inner;
    focus_ring(ui, frame.response.rect, edit.response.has_focus());
    (edit, frame.response.rect)
}

/// The outline a focused field gets: the same stroke egui gives a focused [`egui::TextEdit`].
pub fn focus_ring(ui: &egui::Ui, rect: egui::Rect, focused: bool) {
    if focused {
        ui.painter()
            .rect_stroke(rect, radius::M, ui.visuals().selection.stroke, egui::StrokeKind::Inside);
    }
}

/// A 240-point [`search_field`].
pub fn search_box(ui: &mut egui::Ui, text: &mut String, hint: &str, p: &Palette) {
    search_field(ui, text, hint, 240.0, p);
}

/// A square hotbar button with an icon, tinted when active.
pub fn hotbar_button(ui: &mut egui::Ui, icon: Icon, active: bool, tip: &str, p: &Palette) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(40.0, 40.0), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tip));
    let painter = ui.painter();
    let hovered = response.hovered();
    if active {
        painter.rect_filled(rect, radius::L, p.tint(p.accent, p.hotbar, 0.18));
    } else if hovered {
        painter.rect_filled(rect, radius::L, p.tint(p.text, p.hotbar, 0.08));
    }
    let color = if active {
        p.accent
    } else if hovered {
        p.text
    } else {
        p.muted
    };
    icon.paint(painter, rect.center(), 20.0, color);
    pointer(response).on_hover_text(tip)
}

/// What [`more_button`] allocates; [`more_button_centered`] pads by it. It is a [`size::CONTROL`]
/// square, like every other icon-only button.
const MORE_BUTTON: egui::Vec2 = egui::vec2(size::CONTROL, size::CONTROL);

/// [`more_button`] centered in the cell it is drawn in.
pub fn more_button_centered(ui: &mut egui::Ui, p: &Palette) -> egui::Response {
    ui.add_space(((ui.available_width() - MORE_BUTTON.x) / 2.0).max(0.0));
    more_button(ui, p)
}

/// A frameless "more actions" button: three dots drawn as circles, since the font's ellipsis
/// glyph is too small to hit or see.
pub fn more_button(ui: &mut egui::Ui, p: &Palette) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(MORE_BUTTON, egui::Sense::click());
    let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&response));
    if response.hovered() || open {
        ui.painter().rect_filled(rect, radius::M, p.hover());
    }
    let color = if response.hovered() || open { p.text } else { p.muted };
    for dx in [-5.0, 0.0, 5.0] {
        ui.painter()
            .circle_filled(rect.center() + egui::vec2(dx, 0.0), 1.6, color);
    }
    response.on_hover_text("Actions")
}

/// What a [`Button`] is for, which sets its colours.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Variant {
    /// The everyday button: a subtle fill and a border.
    Secondary,
    /// The one main action of a view or dialog.
    Primary,
    /// A destructive action.
    Danger,
}

/// The app's text button. Every text button is one of these, so they share heights, padding,
/// corner radius and hover, press and disabled states. egui's own button drops its hover state
/// as soon as it is given a fill, which every styled button needs.
///
/// Every button is [`size::CONTROL`] tall, in toolbars, forms, dialogs, rows and cards alike.
/// There is deliberately no smaller variant: see `docs/design.md`.
pub struct Button<'p> {
    label: String,
    variant: Variant,
    min_width: f32,
    chevron: bool,
    icon: Option<Icon>,
    name: Option<String>,
    square: bool,
    p: &'p Palette,
}

impl<'p> Button<'p> {
    pub fn new(label: impl Into<String>, p: &'p Palette) -> Self {
        Self {
            label: label.into(),
            variant: Variant::Secondary,
            min_width: 0.0,
            chevron: false,
            icon: None,
            name: None,
            square: false,
            p,
        }
    }

    /// A drawn icon before the label, or alone when the label is empty.
    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    /// An icon-only button drawn as a [`size::CONTROL`] square, the same footprint as the round
    /// send button beside it. Without this an icon-only button still reserves a text inset on
    /// both sides and comes out wider than it is tall.
    pub fn square(mut self) -> Self {
        self.square = true;
        self
    }

    /// What screen readers and tests call an icon-only button, which has no label to go by.
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    pub fn primary(mut self) -> Self {
        self.variant = Variant::Primary;
        self
    }

    pub fn danger(mut self) -> Self {
        self.variant = Variant::Danger;
        self
    }

    pub fn min_width(mut self, width: f32) -> Self {
        self.min_width = width;
        self
    }

    /// A trailing chevron, for buttons that open a menu.
    pub fn chevron(mut self) -> Self {
        self.chevron = true;
        self
    }
}

impl egui::Widget for Button<'_> {
    fn ui(self, ui: &mut egui::Ui) -> egui::Response {
        let p = self.p;
        let (height, pad, font) = (
            size::CONTROL,
            space::M,
            egui::FontId::new(text::M, crate::theme::medium()),
        );
        let (base, border, text) = match self.variant {
            Variant::Secondary => (p.tint(p.text, p.panel, 0.06), p.border, p.text),
            Variant::Primary => (p.solid(p.accent, p.on_accent), Color32::TRANSPARENT, p.on_accent),
            Variant::Danger => (p.solid(p.error, Color32::WHITE), Color32::TRANSPARENT, Color32::WHITE),
        };
        let galley = ui.painter().layout_no_wrap(self.label.clone(), font, text);
        let chevron = if self.chevron { CHEVRON.x + space::S } else { 0.0 };
        let icon_w = match self.icon {
            Some(_) if self.label.is_empty() => glyph::SIZE,
            Some(_) => glyph::SIZE + space::S,
            None => 0.0,
        };
        let content = galley.size().x + chevron + icon_w;
        let width = if self.square {
            height
        } else {
            (content + 2.0 * pad).max(self.min_width).max(height)
        };
        let (rect, response) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click());
        let enabled = ui.is_enabled();
        let name = self.name.as_deref().unwrap_or(&self.label);
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, name));
        if ui.is_rect_visible(rect) {
            let open = self.chevron && egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&response));
            let hovered = enabled && (response.hovered() || open);
            let pressed = enabled && response.is_pointer_button_down_on();
            let fill = if pressed {
                p.tint(p.text, base, 0.16)
            } else if hovered {
                p.tint(p.text, base, 0.09)
            } else {
                base
            };
            let border = if hovered && self.variant == Variant::Secondary {
                p.tint(p.text, border, 0.25)
            } else {
                border
            };
            let painter = ui.painter();
            painter.rect(
                rect,
                radius::M,
                fill,
                Stroke::new(1.0, border),
                egui::StrokeKind::Inside,
            );
            let mut left = rect.center().x - content / 2.0;
            if let Some(icon) = self.icon {
                let color = if self.variant == Variant::Secondary {
                    p.muted
                } else {
                    text
                };
                icon.paint(
                    painter,
                    egui::pos2(left + glyph::SIZE / 2.0, rect.center().y),
                    glyph::SIZE,
                    color,
                );
                left += icon_w;
            }
            let text_size = galley.size();
            painter.galley(egui::pos2(left, rect.center().y - text_size.y / 2.0), galley, text);
            if self.chevron {
                let c = egui::pos2(left + text_size.x + space::S + CHEVRON.x / 2.0, rect.center().y);
                let color = if self.variant == Variant::Secondary {
                    p.muted
                } else {
                    text
                };
                paint_chevron(painter, c, color);
            }
        }
        pointer(response)
    }
}

/// Size of the drawn "opens a menu" chevron.
const CHEVRON: egui::Vec2 = egui::vec2(8.0, 4.5);

/// A small downward chevron centred on `center`. Drawn, because the bundled fonts' triangle
/// glyphs sit off the text baseline.
fn paint_chevron(painter: &egui::Painter, center: egui::Pos2, color: Color32) {
    Icon::ChevronDown.paint(painter, center, 14.0, color);
}

/// A secondary [`Button`].
pub fn tool_button(ui: &mut egui::Ui, label: &str, p: &Palette) -> egui::Response {
    ui.add(Button::new(label, p))
}

/// A primary [`Button`], for the main action in a view.
pub fn primary_button(ui: &mut egui::Ui, label: &str, p: &Palette) -> egui::Response {
    ui.add(Button::new(label, p).primary())
}

/// A danger [`Button`], for destructive actions.
pub fn danger_button(ui: &mut egui::Ui, label: &str, p: &Palette) -> egui::Response {
    ui.add(Button::new(label, p).danger())
}

/// A secondary [`Button`] with a chevron that opens a menu of `add`'s items.
pub fn menu_button(ui: &mut egui::Ui, label: &str, p: &Palette, add: impl FnOnce(&mut egui::Ui)) -> egui::Response {
    let response = ui.add(Button::new(label, p).chevron());
    egui::Popup::menu(&response).show(add);
    response
}

/// The closed state of a select: a field `width` wide showing `label`, with a chevron. `accent`
/// colours the label, for a select that filters something away. Open its menu with
/// [`egui::Popup::menu`], or use [`select`].
pub fn select_field(ui: &mut egui::Ui, label: &str, width: f32, accent: bool, p: &Palette) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, size::CONTROL), egui::Sense::click());
    let enabled = ui.is_enabled();
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::ComboBox, enabled, label));
    if ui.is_rect_visible(rect) {
        let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&response));
        let hovered = enabled && response.hovered();
        let border = if open {
            ui.visuals().selection.stroke.color
        } else if accent {
            p.tint(p.accent, p.border, 0.5)
        } else if hovered {
            p.tint(p.text, p.border, 0.25)
        } else {
            p.border
        };
        let painter = ui.painter();
        painter.rect(
            rect,
            radius::M,
            p.field(),
            Stroke::new(1.0, border),
            egui::StrokeKind::Inside,
        );
        let pad = space::M;
        let chevron_x = rect.right() - pad - CHEVRON.x / 2.0;
        let text_rect = egui::Rect::from_min_max(
            egui::pos2(rect.left() + pad, rect.top()),
            egui::pos2(chevron_x - CHEVRON.x / 2.0 - space::S, rect.bottom()),
        );
        let color = if accent { p.accent } else { p.text };
        let mut job =
            egui::text::LayoutJob::simple_singleline(label.to_string(), egui::FontId::proportional(text::M), color);
        job.wrap = egui::text::TextWrapping::truncate_at_width(text_rect.width().max(0.0));
        let galley = painter.layout_job(job);
        painter.galley(
            egui::pos2(text_rect.left(), rect.center().y - galley.size().y / 2.0),
            galley,
            color,
        );
        paint_chevron(painter, egui::pos2(chevron_x, rect.center().y), p.muted);
    }
    pointer(response)
}

/// A single-choice select: a [`select_field`] whose menu, filled by `add`, closes on a choice.
pub fn select(
    ui: &mut egui::Ui,
    label: &str,
    width: f32,
    p: &Palette,
    add: impl FnOnce(&mut egui::Ui),
) -> egui::Response {
    let response = select_field(ui, label, width, false, p);
    egui::Popup::menu(&response).width(width).show(|ui| {
        // The list is as wide as the field it opens from, however short its options are.
        ui.set_min_width(width - 2.0 * f32::from(ui.spacing().menu_margin.left));
        add(ui)
    });
    response
}

/// Like [`select`], but keeps the menu open while clicking items inside (e.g. multi-select checkboxes).
pub fn select_multi(
    ui: &mut egui::Ui,
    label: &str,
    width: f32,
    p: &Palette,
    add: impl FnOnce(&mut egui::Ui),
) -> egui::Response {
    let response = select_field(ui, label, width, false, p);
    egui::Popup::menu(&response)
        .width(width)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ui.set_min_width(width - 2.0 * f32::from(ui.spacing().menu_margin.left));
            add(ui)
        });
    response
}

/// One row of a [`select_menu`]: the label, a muted detail right of it, and a check on the chosen
/// one. The chosen row is a neutral raised fill, the same treatment as the model menu.
fn menu_row(ui: &mut egui::Ui, label: &str, detail: &str, chosen: bool, p: &Palette) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), size::MENU_ROW), egui::Sense::click());
    let painter = ui.painter();
    if chosen {
        painter.rect_filled(rect, radius::M, p.tint(p.text, p.card, 0.09));
    } else if response.hovered() {
        painter.rect_filled(rect, radius::M, p.tint(p.text, p.card, 0.05));
    }
    let mid = rect.center().y;
    let mut right = rect.right() - space::S;
    if chosen {
        Icon::Check.paint(painter, egui::pos2(right - 6.5, mid), 13.0, p.muted);
        right -= 13.0 + space::S;
    }
    if !detail.is_empty() {
        let mut job =
            egui::text::LayoutJob::simple_singleline(detail.to_string(), egui::FontId::proportional(text::S), p.muted);
        job.wrap = egui::text::TextWrapping::truncate_at_width(((right - rect.left()) * 0.45).max(0.0));
        let galley = painter.layout_job(job);
        painter.galley(
            egui::pos2(right - galley.size().x, mid - galley.size().y / 2.0),
            galley.clone(),
            p.muted,
        );
        right -= galley.size().x + space::M;
    }
    let left = rect.left() + space::M;
    let mut job = egui::text::LayoutJob::simple_singleline(label.to_string(), egui::FontId::proportional(13.0), p.text);
    job.wrap = egui::text::TextWrapping::truncate_at_width((right - left).max(0.0));
    let galley = painter.layout_job(job);
    painter.galley(egui::pos2(left, mid - galley.size().y / 2.0), galley, p.text);
    // Announced by its label, so tests and screen readers can pick a menu row by name.
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), label));
    pointer(response)
}

/// A single-choice select whose menu is as wide as the field, with roomy rows, a check on the
/// current choice and a muted detail per row (`items` are `(label, detail)`). Returns the index
/// clicked.
pub fn select_menu(
    ui: &mut egui::Ui,
    shown: &str,
    width: f32,
    items: &[(String, String)],
    chosen: Option<usize>,
    p: &Palette,
) -> Option<usize> {
    let response = select_field(ui, shown, width, false, p);
    let mut picked = None;
    egui::Popup::menu(&response).width(width).show(|ui| {
        let inner = width - 2.0 * f32::from(ui.spacing().menu_margin.left);
        ui.set_min_width(inner);
        ui.set_max_width(inner);
        ui.spacing_mut().item_spacing.y = 2.0;
        if items.is_empty() {
            ui.label(RichText::new("Nothing to choose from").color(p.muted));
        }
        egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
            for (index, (label, detail)) in items.iter().enumerate() {
                if menu_row(ui, label, detail, chosen == Some(index), p).clicked() {
                    picked = Some(index);
                }
            }
        });
    });
    picked
}

/// A single-line text field `width` wide and [`size::CONTROL`] tall. Returned as a builder, so
/// callers can still set an id or a monospace font; [`text_field`] adds it as is.
pub fn text_edit<'t>(text: &'t mut dyn egui::TextBuffer, hint: &str, width: f32) -> egui::TextEdit<'t> {
    let margin = margin_xy(space::M, 0.0);
    egui::TextEdit::singleline(text)
        .hint_text(hint)
        .margin(margin)
        .align(egui::Align2::LEFT_CENTER)
        .min_size(egui::vec2(width, size::CONTROL))
        .desired_width(width - margin.sum().x)
}

/// A [`text_edit`] field. A `width` of `f32::INFINITY` takes the rest of the row.
pub fn text_field(ui: &mut egui::Ui, text: &mut String, hint: &str, width: f32) -> egui::Response {
    let width = width.min(ui.available_width());
    ui.add(text_edit(text, hint, width))
}

/// A number field `width` wide and [`size::CONTROL`] tall: drag to change, click to type.
pub fn number_field<N: egui::emath::Numeric>(
    ui: &mut egui::Ui,
    value: &mut N,
    range: std::ops::RangeInclusive<N>,
    speed: f64,
    width: f32,
    p: &Palette,
) -> egui::Response {
    number_field_with(ui, value, range, speed, width, p, |drag| drag)
}

/// [`number_field`] with a say in how the [`egui::DragValue`] is set up (suffix, decimals, ...).
pub fn number_field_with<N: egui::emath::Numeric>(
    ui: &mut egui::Ui,
    value: &mut N,
    range: std::ops::RangeInclusive<N>,
    speed: f64,
    width: f32,
    p: &Palette,
    configure: impl FnOnce(egui::DragValue<'_>) -> egui::DragValue<'_>,
) -> egui::Response {
    ui.scope(|ui| {
        let w = &mut ui.visuals_mut().widgets;
        w.inactive.bg_fill = p.field();
        w.inactive.weak_bg_fill = p.field();
        w.hovered.bg_fill = p.tint(p.text, p.field(), 0.06);
        w.hovered.weak_bg_fill = w.hovered.bg_fill;
        w.hovered.bg_stroke = Stroke::new(1.0, p.tint(p.text, p.border, 0.25));
        // The range limits what the user types or drags to. A value from the cluster or the
        // settings outside it is shown as it is: egui would otherwise clamp it on display, and a
        // workload with more replicas than the range allows would be scaled to the range's end.
        ui.add_sized(
            egui::vec2(width, size::CONTROL),
            configure(
                egui::DragValue::new(value)
                    .range(range)
                    .clamp_existing_to_range(false)
                    .speed(speed),
            ),
        )
    })
    .inner
}

/// A table selection checkbox with a name for assistive technologies.
pub fn checkbox_centered(ui: &mut egui::Ui, checked: &mut bool, name: &str, p: &Palette) -> egui::Response {
    ui.add_space(((ui.available_width() - CHECKBOX_BOX) / 2.0).max(0.0));
    let response = checkbox(ui, checked, "", p);
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, ui.is_enabled(), *checked, name));
    response
}

const CHECKBOX_BOX: f32 = 15.0;

/// Paints a [`checkbox`]'s box with its left edge at `left`, centred on `center_y`, and returns
/// where it went. For rows that are checkboxes as a whole, such as the namespace menu's.
pub fn paint_check_box(
    painter: &egui::Painter,
    left: f32,
    center_y: f32,
    checked: bool,
    hovered: bool,
    p: &Palette,
) -> egui::Rect {
    let b = egui::Rect::from_min_size(
        egui::pos2(left, center_y - CHECKBOX_BOX / 2.0),
        egui::vec2(CHECKBOX_BOX, CHECKBOX_BOX),
    );
    if checked {
        let fill = if hovered {
            p.tint(p.text, p.accent, 0.15)
        } else {
            p.accent
        };
        painter.rect_filled(b, 4.0, fill);
        painter.add(egui::Shape::line(
            vec![
                b.min + egui::vec2(3.5, 7.5),
                b.min + egui::vec2(6.5, 10.5),
                b.min + egui::vec2(11.5, 4.5),
            ],
            Stroke::new(1.8, p.on_accent),
        ));
    } else {
        let border = if hovered { p.accent } else { p.tint(p.text, p.bg, 0.3) };
        painter.rect(
            b,
            4.0,
            p.tint(p.text, p.bg, 0.04),
            Stroke::new(1.0, border),
            egui::StrokeKind::Inside,
        );
    }
    b
}

pub fn checkbox(ui: &mut egui::Ui, checked: &mut bool, label: &str, p: &Palette) -> egui::Response {
    const BOX: f32 = CHECKBOX_BOX;
    let galley = (!label.is_empty()).then(|| {
        ui.painter()
            .layout_no_wrap(label.to_string(), egui::TextStyle::Body.resolve(ui.style()), p.text)
    });
    let text_width = galley.as_ref().map_or(0.0, |g| g.size().x + space::S);
    let height = galley
        .as_ref()
        .map_or(ui.spacing().interact_size.y, |g| size::CONTROL_S.max(g.size().y));
    let size = egui::vec2(BOX + text_width, height);
    let (rect, mut response) = ui.allocate_exact_size(size, egui::Sense::click());
    if response.clicked() {
        *checked = !*checked;
        response.mark_changed();
    }
    let enabled = ui.is_enabled();
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, enabled, *checked, label));
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let b = paint_check_box(painter, rect.left(), rect.center().y, *checked, response.hovered(), p);
        if let Some(galley) = galley {
            painter.galley(
                egui::pos2(b.right() + space::S, rect.center().y - galley.size().y / 2.0),
                galley,
                p.text,
            );
        }
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// The frame shared by modal dialogs.
pub fn dialog_frame(p: &Palette) -> egui::Frame {
    egui::Frame::new()
        .fill(p.panel)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(radius::XL)
        .inner_margin(margin(space::XL))
        .shadow(egui::Shadow {
            offset: [0, 10],
            blur: 30,
            spread: 0,
            color: Color32::from_black_alpha(90),
        })
}

/// A dialog's title, with an optional muted line under it.
pub fn dialog_title(ui: &mut egui::Ui, title: &str, subtitle: &str, p: &Palette) {
    ui.label(RichText::new(title).size(text::XL).semibold().color(p.text));
    if !subtitle.is_empty() {
        ui.add_space(space::S);
        ui.add(egui::Label::new(RichText::new(subtitle).color(p.muted)).wrap());
    }
    ui.add_space(space::L);
}

/// A dialog's button row, right-aligned. Add the primary button first: it ends up on the right.
///
/// The row gets a fixed height; a bare right-to-left layout would take all the height the modal
/// offers and stretch the dialog.
pub fn dialog_footer(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    ui.add_space(space::L);
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), size::CONTROL),
        egui::Layout::right_to_left(egui::Align::Center),
        add,
    );
}

/// Outcome of displaying a [`confirm_modal`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmResult {
    Open,
    Confirmed,
    Cancelled,
}

/// Default confirmation modal for destructive or irreversible actions across Kaleido.
/// Uses [`dialog_frame`], [`dialog_title`], and [`dialog_footer`].
#[allow(clippy::too_many_arguments)]
pub fn confirm_modal(
    ctx: &egui::Context,
    id: &str,
    title: &str,
    subtitle: &str,
    details: &[String],
    confirm_label: &str,
    danger: bool,
    p: &Palette,
) -> ConfirmResult {
    let mut result = ConfirmResult::Open;
    let modal = egui::Modal::new(egui::Id::unique(id))
        .frame(dialog_frame(p))
        .backdrop_color(Color32::from_black_alpha(150))
        .show(ctx, |ui| {
            ui.set_width(width::DIALOG);
            dialog_title(ui, title, subtitle, p);
            if !details.is_empty() {
                egui::Frame::new()
                    .fill(p.terminal_bg)
                    .stroke(Stroke::new(1.0, p.border))
                    .corner_radius(radius::M)
                    .inner_margin(margin(space::M))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        for text in details {
                            ui.horizontal_top(|ui| {
                                let dot_color = if danger { p.error } else { p.warning };
                                ui.label(RichText::new("\u{2022}").color(dot_color));
                                ui.add(egui::Label::new(RichText::new(text).color(p.text)).wrap());
                            });
                        }
                    });
            }
            dialog_footer(ui, |ui| {
                let mut btn = Button::new(confirm_label, p);
                btn = if danger { btn.danger() } else { btn.primary() };
                if ui.add(btn).clicked() {
                    result = ConfirmResult::Confirmed;
                }
                if ui.add(Button::new("Cancel", p)).clicked() {
                    result = ConfirmResult::Cancelled;
                }
            });
        });
    if result == ConfirmResult::Open && modal.should_close() {
        ConfirmResult::Cancelled
    } else {
        result
    }
}

/// The narrowest a [`theme_preview`] is drawn.
pub const THEME_PREVIEW_WIDTH: f32 = 208.0;

/// A miniature of a theme: hotbar, sidebar, content with text lines, an accent button and the
/// ANSI colours, `width` wide. Returns the click response.
pub fn theme_preview(
    ui: &mut egui::Ui,
    theme: &crate::theme::Theme,
    width: f32,
    selected: bool,
    p: &Palette,
) -> egui::Response {
    let size = egui::vec2(width, 150.0);
    let scale = width / THEME_PREVIEW_WIDTH;
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    let t = theme.palette;
    let painter = ui.painter();
    let preview = egui::Rect::from_min_size(rect.min, egui::vec2(size.x, 112.0));
    painter.rect_filled(preview, 8.0, t.bg);
    let hot = egui::Rect::from_min_size(preview.min, egui::vec2(18.0, preview.height()));
    painter.rect_filled(
        hot,
        egui::CornerRadius {
            nw: 8,
            sw: 8,
            ne: 0,
            se: 0,
        },
        t.hotbar,
    );
    let side = egui::Rect::from_min_size(preview.min + egui::vec2(18.0, 0.0), egui::vec2(52.0, preview.height()));
    painter.rect_filled(side, 0.0, t.sidebar);
    for i in 0..3 {
        let y = preview.top() + 14.0 + i as f32 * 12.0;
        painter.circle_filled(
            egui::pos2(hot.center().x, y),
            4.0,
            if i == 0 { t.accent } else { t.muted },
        );
        let w = if i == 1 { 34.0 } else { 26.0 };
        let r = egui::Rect::from_min_size(egui::pos2(side.left() + 7.0, y - 2.5), egui::vec2(w, 5.0));
        painter.rect_filled(r, 2.0, if i == 1 { t.accent } else { t.muted.gamma_multiply(0.7) });
    }
    let content_left = side.right() + 10.0;
    for (i, w) in [96.0 * scale, 72.0 * scale, 110.0 * scale, 60.0 * scale]
        .iter()
        .enumerate()
    {
        let y = preview.top() + 14.0 + i as f32 * 11.0;
        let color = if i == 0 { t.text } else { t.muted };
        painter.rect_filled(
            egui::Rect::from_min_size(egui::pos2(content_left, y), egui::vec2(*w, 5.0)),
            2.0,
            color,
        );
    }
    let button = egui::Rect::from_min_size(egui::pos2(content_left, preview.top() + 62.0), egui::vec2(46.0, 14.0));
    painter.rect_filled(button, 4.0, t.accent);
    for (i, color) in [t.ok, t.pending, t.error].iter().enumerate() {
        painter.circle_filled(
            egui::pos2(button.right() + 12.0 + i as f32 * 12.0, button.center().y),
            4.0,
            *color,
        );
    }
    let sw = (preview.right() - content_left - 8.0) / 8.0;
    for i in 0..8 {
        let r = egui::Rect::from_min_size(
            egui::pos2(content_left + i as f32 * sw, preview.bottom() - 20.0),
            egui::vec2(sw - 2.0, 10.0),
        );
        painter.rect_filled(r, 2.0, t.ansi[i + 8]);
    }
    let stroke = if selected {
        Stroke::new(2.0, p.accent)
    } else if response.hovered() {
        Stroke::new(1.0, p.text.gamma_multiply(0.6))
    } else {
        Stroke::new(1.0, p.border)
    };
    painter.rect_stroke(preview, 8.0, stroke, egui::StrokeKind::Outside);
    // The accent border and name colour mark the current theme; no check glyph, since egui's
    // bundled fonts have none.
    let label = theme.name;
    painter.text(
        egui::pos2(rect.left() + 2.0, preview.bottom() + 18.0),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(text::M),
        if selected { p.accent } else { p.text },
    );
    painter.text(
        egui::pos2(rect.right() - 2.0, preview.bottom() + 18.0),
        egui::Align2::RIGHT_CENTER,
        if theme.dark { "dark" } else { "light" },
        egui::FontId::proportional(text::S),
        p.muted,
    );
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A centred message for empty or failed states.
pub fn empty(ui: &mut egui::Ui, title: &str, detail: &str, p: &Palette) {
    empty_with_icon(ui, title, detail, Icon::Layers, p);
}

fn empty_with_icon(ui: &mut egui::Ui, title: &str, detail: &str, icon: Icon, p: &Palette) {
    ui.vertical_centered(|ui| {
        ui.add_space((ui.available_height() * 0.28).clamp(space::XXL, 180.0));
        let (rect, _) = ui.allocate_exact_size(egui::vec2(56.0, 56.0), egui::Sense::hover());
        ui.painter().rect_filled(rect, 16.0, p.tint(p.accent, p.bg, 0.12));
        icon.paint(ui.painter(), rect.center(), 25.0, p.accent);
        ui.add_space(space::M);
        ui.label(RichText::new(title).size(text::XXL).semibold().color(p.text));
        if !detail.is_empty() {
            ui.add_space(space::XS);
            ui.add(egui::Label::new(RichText::new(detail).color(p.muted)).wrap());
        }
    });
}

/// Page-level loading is separate from a background refresh of visible data.
fn page_loading(ui: &mut egui::Ui, p: &Palette) {
    ui.vertical_centered(|ui| {
        ui.add_space((ui.available_height() * 0.28).clamp(space::XXL, 180.0));
        ui.add(egui::Spinner::new());
        ui.add_space(space::S);
        ui.label(RichText::new("Loading…").color(p.muted));
    });
}

/// Returns true when a manual retry was requested. Live lists retry themselves.
fn page_error(
    ui: &mut egui::Ui,
    title: &str,
    summary: &str,
    error: &str,
    icon: Icon,
    retry: bool,
    p: &Palette,
) -> bool {
    let id = ui.scope_id().with((title, error));
    let mut expanded = ui.data(|d| d.get_temp::<bool>(id).unwrap_or_default());
    let mut clicked = false;
    scroll_to_edge(ui, pad::PAGE_X, |ui| {
        ui.vertical_centered(|ui| {
            ui.set_max_width(ui.available_width().min(width::DIALOG_WIDE));
            empty_with_icon(ui, title, summary, icon, p);
            ui.add_space(space::M);
            if retry {
                clicked = ui.add(Button::new("Try again", p).icon(Icon::Reload)).clicked();
                ui.add_space(space::S);
            }
            let label = if expanded { "Hide details" } else { "Error details" };
            if ui.add(Button::new(label, p)).clicked() {
                expanded = !expanded;
                ui.data_mut(|d| d.insert_temp(id, expanded));
            }
            if expanded {
                ui.add_space(space::M);
                if ui.add(Button::new("Copy error", p).icon(Icon::Copy)).clicked() {
                    copy(ui.ctx(), error, "error");
                }
                ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                    ui.add(egui::Label::new(error).wrap().selectable(true));
                });
            }
        });
    });
    clicked
}
