//! The hotbar on the far left and the cluster catalog page.

use eframe::egui::{self, Align, Color32, Layout, RichText, Stroke};

use super::{margin_xy, radius, size, space};

use crate::app::{Action, App, ConnState, Screen};
use crate::k8s::kinds::Page;
use std::collections::{BTreeMap, HashMap};

use crate::catalog::ClusterEntry;
use crate::settings::AvatarMark;
use crate::theme::Weight as _;
use crate::theme::{self, Palette};

#[derive(Default)]
pub struct CatalogView {
    search: String,
    /// The cluster whose icon editor is open.
    pub icon_editor: Option<String>,
}

/// Colours offered for avatars. Stored as `#rrggbb`, so they compare equal to the saved value.
const ICON_COLORS: [&str; 8] = [
    "#4F8CFF", "#22C55E", "#F59E0B", "#EF4444", "#A855F7", "#EC4899", "#14B8A6", "#64748B",
];

fn status_of(app: &App, id: &str, p: &Palette) -> Option<(egui::Color32, &'static str)> {
    app.clusters.get(id).map(|v| match v.state {
        ConnState::Ready(_) => (p.ok, "connected"),
        ConnState::Connecting(_) => (p.pending, "connecting"),
        ConnState::Failed(_) => (p.error, "failed"),
    })
}

/// The name a cluster shows: its display name if the user set one, else its context.
fn display_name(app: &App, c: &ClusterEntry) -> String {
    app.cluster_name(c)
}

fn parse_hex(hex: &str) -> Option<Color32> {
    let digits = hex.strip_prefix('#')?;
    if digits.len() != 6 {
        return None;
    }
    let v = u32::from_str_radix(digits, 16).ok()?;
    Some(Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8))
}

/// The symbols a cluster avatar can carry instead of its initials: the id settings store, the icon
/// drawn on the colour, and the name the icon editor lists it under.
pub const SYMBOLS: [(&str, super::Icon, &str); 43] = [
    ("cluster", super::Icon::Cluster, "Cluster"),
    ("kubernetes", super::Icon::Kubernetes, "Kubernetes"),
    ("helm", super::Icon::Helm, "Helm"),
    ("istio", super::Icon::Istio, "Istio"),
    ("cert-manager", super::Icon::CertManager, "cert-manager"),
    ("server", super::Icon::Server, "Server"),
    ("database", super::Icon::Database, "Database"),
    ("cube", super::Icon::Cube, "Cube"),
    ("layers", super::Icon::Layers, "Layers"),
    ("network", super::Icon::Network, "Network"),
    ("cloud", super::Icon::Cloud, "Cloud"),
    ("globe", super::Icon::Globe, "Globe"),
    ("signal", super::Icon::Signal, "Signal"),
    ("terminal", super::Icon::Terminal, "Terminal"),
    ("code", super::Icon::Code, "Code"),
    ("branch", super::Icon::Branch, "Git branch"),
    ("folder", super::Icon::Folder, "Folder"),
    ("book", super::Icon::Book, "Book"),
    ("tag", super::Icon::Tag, "Tag"),
    ("shield", super::Icon::Shield, "Shield"),
    ("lock", super::Icon::Lock, "Lock"),
    ("key", super::Icon::Key, "Key"),
    ("eye", super::Icon::Eye, "Eye"),
    ("compass", super::Icon::Compass, "Compass"),
    ("pin", super::Icon::Pin, "Pin"),
    ("flag", super::Icon::Flag, "Flag"),
    ("anchor", super::Icon::Anchor, "Anchor"),
    ("rocket", super::Icon::Rocket, "Rocket"),
    ("gauge", super::Icon::Gauge, "Gauge"),
    ("chart", super::Icon::Chart, "Chart"),
    ("pulse", super::Icon::Pulse, "Pulse"),
    ("flame", super::Icon::Flame, "Flame"),
    ("bolt", super::Icon::Bolt, "Bolt"),
    ("bug", super::Icon::Bug, "Bug"),
    ("wrench", super::Icon::Wrench, "Wrench"),
    ("bell", super::Icon::Bell, "Bell"),
    ("person", super::Icon::Person, "Person"),
    ("sun", super::Icon::Sun, "Sun"),
    ("moon", super::Icon::Moon, "Moon"),
    ("snowflake", super::Icon::Snowflake, "Snowflake"),
    ("waves", super::Icon::Waves, "Waves"),
    ("diamond", super::Icon::Diamond, "Diamond"),
    ("sparkle", super::Icon::Sparkle, "Sparkle"),
];

/// The size of one avatar style tile in the icon editor.
const TILE: f32 = 32.0;
/// How many rows of avatar styles the icon editor shows before they scroll.
const TILE_ROWS: usize = 3;

/// The icon a saved symbol id names, if this build still has it.
fn symbol_icon(id: &str) -> Option<super::Icon> {
    SYMBOLS
        .iter()
        .find(|(symbol, ..)| *symbol == id)
        .map(|(_, icon, _)| *icon)
}

/// What the icon editor calls a mark, for the tooltip on its tile.
fn mark_label(mark: &AvatarMark) -> &str {
    match mark {
        AvatarMark::Initials => "Initials",
        AvatarMark::Plain => "Plain colour",
        AvatarMark::Symbol(id) => SYMBOLS
            .iter()
            .find(|(symbol, ..)| symbol == id)
            .map_or("Symbol", |(_, _, label)| label),
    }
}

/// Ink that reads on a cluster colour: dark on a light colour the user picked, white otherwise.
fn avatar_ink(color: Color32, chosen: bool) -> Color32 {
    let bright = (0.2126 * color.r() as f32 + 0.7152 * color.g() as f32 + 0.0722 * color.b() as f32) > 150.0;
    if chosen && bright {
        Color32::from_gray(20)
    } else {
        Color32::WHITE
    }
}

/// Paints a cluster's colour across `rect` and draws what sits on it: its initials, a symbol, or
/// nothing at all.
fn paint_avatar(
    painter: &egui::Painter,
    rect: egui::Rect,
    color: Color32,
    ink: Color32,
    mark: &AvatarMark,
    name: &str,
) {
    let size = rect.width();
    painter.rect_filled(rect, size * 0.24, color);
    match mark {
        AvatarMark::Plain => {}
        AvatarMark::Symbol(id) => {
            if let Some(icon) = symbol_icon(id) {
                icon.paint(painter, rect.center(), size * 0.58, ink);
            }
        }
        AvatarMark::Initials => {
            let label = theme::avatar_label(name);
            // A three-letter label (`DEV`) needs a size down from two-letter initials so that it
            // keeps its margins.
            let font = if label.chars().count() > 2 {
                size * 0.32
            } else {
                size * 0.4
            };
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                &label,
                egui::FontId::new(font, theme::semibold()),
                ink,
            );
        }
    }
}

/// A cluster's avatar: its uploaded picture, else its chosen colour with its initials, a symbol, or
/// nothing on it. Used everywhere a cluster is shown with an icon.
pub fn cluster_avatar(ui: &mut egui::Ui, app: &App, id: &str, name: &str, size: f32) -> egui::Response {
    avatar_in(ui, &app.icon_textures, &app.settings.cluster_icons, id, name, size)
}

/// [`cluster_avatar`] from the parts it reads, for code that has them without the whole app.
pub fn avatar_in(
    ui: &mut egui::Ui,
    textures: &HashMap<String, egui::TextureHandle>,
    icons: &BTreeMap<String, crate::settings::ClusterIcon>,
    id: &str,
    name: &str,
    size: f32,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::click());
    paint_avatar_at(ui, textures, icons, id, name, rect);
    response
}

/// Paints a cluster's avatar into `rect` without allocating an interactive widget, for surfaces
/// like the titlebar whose own drag area covers the whole bar.
pub fn paint_avatar_at(
    ui: &egui::Ui,
    textures: &HashMap<String, egui::TextureHandle>,
    icons: &BTreeMap<String, crate::settings::ClusterIcon>,
    id: &str,
    name: &str,
    rect: egui::Rect,
) {
    let size = rect.width();
    if let Some(texture) = textures.get(id) {
        egui::Image::new(texture).corner_radius(size * 0.24).paint_at(ui, rect);
        return;
    }
    let icon = icons.get(id);
    let chosen = icon.and_then(|icon| icon.color.as_deref()).and_then(parse_hex);
    let color = chosen.unwrap_or_else(|| theme::avatar_color(name));
    let mark = icon.map(|icon| icon.mark.clone()).unwrap_or_default();
    paint_avatar(
        ui.painter(),
        rect,
        color,
        avatar_ink(color, chosen.is_some()),
        &mark,
        name,
    );
}

/// The hotbar on the far left: the logo (to the catalog), pinned and connected clusters, and the
/// assistant, command palette and preferences at the bottom.
pub fn hotbar(root: &mut egui::Ui, app: &mut App, actions: &mut Vec<Action>) {
    let p = app.palette;
    egui::Panel::left("hotbar")
        .exact_size(super::width::HOTBAR)
        .resizable(false)
        .frame(
            egui::Frame::new()
                .fill(p.hotbar)
                .inner_margin(margin_xy(space::M, space::M)),
        )
        .show(root, |ui| {
            ui.vertical_centered(|ui| {
                ui.spacing_mut().item_spacing.y = space::S;
                let catalog = matches!(app.screen, Screen::Catalog);
                let (rect, logo) = ui.allocate_exact_size(egui::vec2(40.0, 40.0), egui::Sense::click());
                if catalog || logo.hovered() {
                    let amount = if catalog { 0.1 } else { 0.06 };
                    ui.painter()
                        .rect_filled(rect, radius::L, p.tint(p.text, p.hotbar, amount));
                }
                egui::Image::new(&super::logo(ui.ctx())).paint_at(
                    ui,
                    egui::Rect::from_center_size(rect.center(), egui::Vec2::splat(size::HOTBAR_ICON)),
                );
                logo.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Catalog"));
                if logo
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text("Catalog: all clusters")
                    .clicked()
                {
                    actions.push(Action::ShowCatalog);
                }
                let line = ui.available_rect_before_wrap();
                ui.painter().hline(
                    (line.left() + space::XS)..=(line.right() - space::XS),
                    line.top(),
                    Stroke::new(1.0, p.border),
                );
                // Clear of the separator, and of the open cluster's ring, which reaches 5 points out.
                ui.add_space(space::M);
                clusters(ui, app, &p, actions);
                if super::hotbar_button(ui, super::Icon::Plus, false, "Add clusters from kubeconfig", &p).clicked() {
                    actions.push(Action::AddKubeconfig);
                }
            });
            ui.with_layout(Layout::bottom_up(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.y = space::XS;
                let prefs = matches!(app.screen, Screen::Preferences);
                if super::hotbar_button(ui, super::Icon::Gear, prefs, "Preferences", &p).clicked() {
                    actions.push(Action::ShowPreferences);
                }
                let keys = if cfg!(target_os = "macos") { "⌘K" } else { "Ctrl+K" };
                if super::hotbar_button(
                    ui,
                    super::Icon::Command,
                    false,
                    &format!("Command palette ({keys})"),
                    &p,
                )
                .clicked()
                {
                    actions.push(Action::CommandPalette);
                }
                let active_cluster_ready = matches!(&app.screen, Screen::Cluster(id)
                    if app.clusters.get(id).and_then(|view| view.conn()).is_some());
                if active_cluster_ready {
                    let chat_keys = if cfg!(target_os = "macos") { "⌘J" } else { "Ctrl+J" };
                    let in_chat = matches!(&app.screen, Screen::Cluster(id)
                        if app.clusters.get(id).is_some_and(|v| v.page == Page::Chat));
                    if super::hotbar_button(
                        ui,
                        super::Icon::Sparkle,
                        in_chat,
                        &format!("AI Assistant ({chat_keys})"),
                        &p,
                    )
                    .clicked()
                    {
                        actions.push(Action::OpenChat);
                    }
                }
            });
        });
}

/// A pinned avatar being dragged to a new place in the hotbar. Only the left button starts one, so
/// right-clicking an avatar still opens its menu.
#[derive(Clone)]
struct HotbarDrag {
    id: String,
    name: String,
    press: egui::Pos2,
    moving: bool,
}

/// How far the pointer travels before a press counts as a drag, so a plain click still connects.
const DRAG_SLOP: f32 = 4.0;

/// Pinned clusters, then connected ones that aren't pinned. The open one gets an accent ring.
/// Press the left button on a pinned avatar and drag to reorder: it snaps into the nearest gap.
fn clusters(ui: &mut egui::Ui, app: &App, p: &Palette, actions: &mut Vec<Action>) {
    let pinned = &app.settings.hotbar;
    let mut ids = pinned.clone();
    for id in app.clusters.keys() {
        if !ids.contains(id) {
            ids.push(id.clone());
        }
    }
    let drag_key = egui::Id::unique("hotbar-drag");
    let mut drag: Option<HotbarDrag> = ui.data(|d| d.get_temp(drag_key));
    // Each pinned avatar's place in the pinned list and where it is on screen, for snapping.
    let mut slots: Vec<(usize, egui::Rect)> = Vec::new();

    // Room for each avatar's ring (3 points out, 2 wide) with a gap between neighbours.
    let previous_spacing = ui.spacing().item_spacing.y;
    ui.spacing_mut().item_spacing.y = space::L;
    for id in ids {
        let Some(entry) = app.catalog.clusters.iter().find(|c| c.id == id) else {
            continue;
        };
        let name = display_name(app, entry);
        let active = matches!(&app.screen, Screen::Cluster(a) if *a == id);
        let r = cluster_avatar(ui, app, &id, &name, size::HOTBAR_ICON);
        if let Some(index) = pinned.iter().position(|h| *h == id) {
            slots.push((index, r.rect));
            if drag.is_none()
                && r.contains_pointer()
                && ui.input(|i| i.pointer.button_pressed(egui::PointerButton::Primary))
            {
                let press = ui.ctx().pointer_interact_pos().unwrap_or(r.rect.center());
                drag = Some(HotbarDrag {
                    id: id.clone(),
                    name: name.clone(),
                    press,
                    moving: false,
                });
            }
        }
        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &name));
        if active {
            ui.painter().rect_stroke(
                r.rect.expand(3.0),
                radius::L,
                Stroke::new(2.0, p.accent),
                egui::StrokeKind::Outside,
            );
        } else if !r.hovered() {
            // Dim the others so the open cluster stands out.
            ui.painter().rect_filled(r.rect, 9.0, p.hotbar.gamma_multiply(0.35));
        }
        if let Some((color, _)) = status_of(app, &id, p) {
            let c = r.rect.right_bottom() + egui::vec2(-1.0, -1.0);
            ui.painter().circle_filled(c, 5.5, p.hotbar);
            ui.painter().circle_filled(c, 3.8, color);
        }
        let r = r.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(&name);
        if r.clicked() {
            actions.push(Action::Connect(id.clone()));
        }
        r.context_menu(|ui| {
            if app.clusters.contains_key(&id) && ui.button("Disconnect").clicked() {
                actions.push(Action::Disconnect(id.clone()));
                ui.close();
            }
            if pinned.contains(&id) {
                if ui.button("Remove from hotbar").clicked() {
                    actions.push(Action::Unpin(id.clone()));
                    ui.close();
                }
            } else if ui.button("Pin to hotbar").clicked() {
                actions.push(Action::Pin(id.clone()));
                ui.close();
            }
            if ui.button("Change icon").clicked() {
                actions.push(Action::EditIcon(id.clone()));
                ui.close();
            }
            if ui.button("Edit kubeconfig").clicked() {
                actions.push(Action::EditKubeconfig(entry.kubeconfig.clone()));
                ui.close();
            }
        });
    }
    ui.spacing_mut().item_spacing.y = previous_spacing;
    hotbar_drag(ui, app, p, drag, drag_key, &slots, actions);
}

/// Carries a pinned avatar with the pointer once the left button has moved past the slop, shows
/// the slot it would snap into, and on release moves it there.
fn hotbar_drag(
    ui: &mut egui::Ui,
    app: &App,
    p: &Palette,
    drag: Option<HotbarDrag>,
    key: egui::Id,
    slots: &[(usize, egui::Rect)],
    actions: &mut Vec<Action>,
) {
    let Some(mut drag) = drag else {
        ui.data_mut(|d| d.remove::<HotbarDrag>(key));
        return;
    };
    let ctx = ui.ctx().clone();
    let pos = ctx.pointer_interact_pos();
    if !ui.input(|i| i.pointer.primary_down()) {
        // Released: move it to the slot it snapped to, unless it was only a click or stayed put.
        if drag.moving
            && let Some(pos) = pos
            && let Some(from) = app.settings.hotbar.iter().position(|h| *h == drag.id)
        {
            let (slot, _) = snap(slots, pos.y, app.settings.hotbar.len());
            if slot != from && slot != from + 1 {
                actions.push(Action::MoveHotbar(drag.id.clone(), slot));
            }
        }
        ui.data_mut(|d| d.remove::<HotbarDrag>(key));
        return;
    }
    if let Some(pos) = pos {
        if !drag.moving && pos.distance(drag.press) > DRAG_SLOP {
            drag.moving = true;
        }
        if drag.moving {
            ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
            egui::Area::new(egui::Id::unique("hotbar-ghost"))
                .order(egui::Order::Tooltip)
                .interactable(false)
                .fixed_pos(pos - egui::vec2(18.0, 18.0))
                .show(&ctx, |ui| {
                    cluster_avatar(ui, app, &drag.id, &drag.name, 36.0);
                });
            if let Some(from) = app.settings.hotbar.iter().position(|h| *h == drag.id)
                && let Some((_, first)) = slots.first()
            {
                let (slot, y) = snap(slots, pos.y, app.settings.hotbar.len());
                if slot != from && slot != from + 1 {
                    ui.painter().hline(first.x_range(), y, Stroke::new(2.0, p.accent));
                }
            }
        }
    }
    ui.data_mut(|d| d.insert_temp(key, drag));
}

/// The slot nearest the pointer's height, as an index into the pinned list to insert at, and the
/// y of the line that marks it. Slots sit in the gaps between the avatars.
fn snap(slots: &[(usize, egui::Rect)], y: f32, pinned_len: usize) -> (usize, f32) {
    match slots.iter().find(|(_, r)| y < r.center().y) {
        Some((index, r)) => (*index, r.top() - space::L / 2.0),
        None => match slots.last() {
            Some((index, r)) => (index + 1, r.bottom() + space::L / 2.0),
            None => (pinned_len, y),
        },
    }
}

pub fn show(root: &mut egui::Ui, app: &mut App, actions: &mut Vec<Action>) {
    let p = app.palette;
    egui::CentralPanel::default()
        .frame(super::page_frame(&p))
        .show(root, |ui| {
            // Header: the title with a live count, and the actions on the right.
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = space::XXS;
                    ui.label(
                        RichText::new("Cluster catalog")
                            .size(super::text::XXL)
                            .semibold()
                            .color(p.text),
                    );
                    let n = app.catalog.clusters.len();
                    let connected = app.clusters.len();
                    ui.label(
                        RichText::new(format!(
                            "{n} cluster{} · {connected} connected",
                            if n == 1 { "" } else { "s" }
                        ))
                        .color(p.muted),
                    );
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(super::Button::new("Add clusters", &p).primary().icon(super::Icon::Plus))
                        .clicked()
                    {
                        actions.push(Action::AddKubeconfig);
                    }
                    let reloading = app
                        .catalog_reloading_until
                        .is_some_and(|until| std::time::Instant::now() < until);
                    if reloading {
                        ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
                    }
                    let label = if reloading { "Reloading" } else { "Reload" };
                    if ui
                        .add_enabled(!reloading, super::Button::new(label, &p).icon(super::Icon::Reload))
                        .clicked()
                    {
                        actions.push(Action::ReloadCatalog);
                    }
                });
            });
            ui.add_space(space::L);
            super::search_field(
                ui,
                &mut app.catalog_view.search,
                "Filter clusters",
                super::width::PAGE_SEARCH,
                &p,
            );
            ui.add_space(space::M);
            for (path, err) in &app.catalog.errors {
                ui.colored_label(p.error, format!("{}: {err}", path.display()));
            }
            if app.catalog.clusters.is_empty() {
                super::empty(
                    ui,
                    "No clusters found",
                    "Add a kubeconfig file, or set $KUBECONFIG, to see clusters here.",
                    &p,
                );
                return;
            }

            let needle = app.catalog_view.search.to_lowercase();
            let rows: Vec<ClusterEntry> = app
                .catalog
                .clusters
                .iter()
                .filter(|c| {
                    needle.is_empty()
                        || display_name(app, c).to_lowercase().contains(&needle)
                        || c.context.to_lowercase().contains(&needle)
                        || c.server.to_lowercase().contains(&needle)
                })
                .cloned()
                .collect();
            if rows.is_empty() {
                super::empty_with_icon(
                    ui,
                    "No matching clusters",
                    "Try a different search.",
                    super::Icon::Search,
                    &p,
                );
                return;
            }

            let app: &App = app;
            grid(ui, app, &rows, &p, actions);
        });
}

/// Narrowest card the grid hands out, before it starts dropping columns.
const MIN_CARD: f32 = 300.0;
/// Widest card. A row with room to spare stays left-aligned rather than stretching cards further.
const MAX_CARD: f32 = 420.0;
/// Every card is at least this tall, so the cards in a row line up whatever their text.
const CARD_HEIGHT: f32 = 128.0;

/// The grid of cluster cards, in kubeconfig order. Starring a card doesn't move it.
fn grid(ui: &mut egui::Ui, app: &App, rows: &[ClusterEntry], p: &Palette, actions: &mut Vec<Action>) {
    let gap = super::CARD_GAP;
    let page_width = ui.available_width();
    // The scroll bar sits in the page's gutter, like every other scrolling page.
    super::scroll_to_edge(ui, super::pad::PAGE_X, |ui| {
        ui.spacing_mut().item_spacing = egui::vec2(gap, gap);
        // As many cards per row as fit at a readable width; the row shares the width evenly.
        let avail = ui.available_width().min(page_width);
        let cols = (((avail + gap) / (MIN_CARD + gap)).floor() as usize).max(1);
        let stride = ((avail + gap) / cols as f32).min(MAX_CARD + gap);
        for chunk in rows.chunks(cols) {
            ui.horizontal_top(|ui| {
                // Anchor each right edge to the row so pixel rounding cannot accumulate.
                let left = ui.cursor().left();
                for (index, c) in chunk.iter().enumerate() {
                    let right = left + stride * (index + 1) as f32 - gap;
                    let card_w = right - ui.cursor().left();
                    ui.vertical(|ui| {
                        ui.set_width(card_w);
                        cluster_card(ui, app, c, card_w, p, actions);
                    });
                }
            });
        }
    });
}

/// One cluster card: avatar and name up top, where the cluster lives, and its connection details
/// and actions below. Every card in a row is `width` wide and `CARD_HEIGHT` tall.
fn cluster_card(ui: &mut egui::Ui, app: &App, c: &ClusterEntry, width: f32, p: &Palette, actions: &mut Vec<Action>) {
    let name = display_name(app, c);
    let status = status_of(app, &c.id, p);
    let connected = app.clusters.contains_key(&c.id);
    let ready = status.is_some_and(|(_, label)| label == "connected");
    let pinned = app.settings.hotbar.contains(&c.id);
    let path = c.kubeconfig.display().to_string();

    // Where the star sits, and whether its own widget saw the click. The card-wide click area below
    // is registered after the star, so egui hands it the click first; the card checks the
    // pointer against this rect and toggles the pin instead of connecting.
    let mut star_rect = egui::Rect::NOTHING;
    let mut star_clicked = false;
    let inner = super::card_frame(p).show(ui, |ui| {
        // The frame adds its margin and border around this, so take those off both sizes. Set from
        // the card's width, not from what is left of the row, so every card in a row matches.
        ui.set_width(width - 2.0 * space::L - 2.0);
        ui.set_min_height(CARD_HEIGHT - 2.0 * space::L - 2.0);
        ui.spacing_mut().item_spacing.y = space::S;
        // Head: avatar, then the name and server. The text column is sized to leave the star its
        // slot, so a long name truncates instead of pushing the star out of the card.
        ui.horizontal(|ui| {
            let avatar = cluster_avatar(ui, app, &c.id, &name, 36.0);
            if let Some((color, _)) = status {
                let dot = avatar.rect.right_bottom() + egui::vec2(-1.0, -1.0);
                ui.painter().circle_filled(dot, 5.5, p.card);
                ui.painter().circle_filled(dot, 3.8, color);
            }
            ui.add_space(space::S);
            // Leave room for the star and the gap before it, or the card grows past its column.
            let text_w = ui.available_width() - size::CONTROL - ui.spacing().item_spacing.x;
            // Set the width, not just the space: the star then sits in the same place on every card.
            ui.scope(|ui| {
                ui.set_width(text_w);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = space::XXS;
                    // The name connects, like the Connect button at the foot of the card.
                    let name = ui
                        .add(
                            egui::Label::new(RichText::new(&name).size(super::text::L).semibold())
                                .truncate()
                                .sense(egui::Sense::click()),
                        )
                        .on_hover_cursor(egui::CursorIcon::PointingHand);
                    name.context_menu(|ui| card_menu(ui, c, connected, pinned, actions));
                    if name.clicked() {
                        actions.push(Action::Connect(c.id.clone()));
                    }
                    ui.add(egui::Label::new(RichText::new(&c.server).size(12.0).color(p.muted)).truncate());
                });
            });
            let (icon, tip) = if pinned {
                (super::Icon::StarFilled, "Unpin from hotbar")
            } else {
                (super::Icon::Star, "Pin to hotbar")
            };
            let star = super::icon_button(ui, icon, tip, p);
            star_rect = star.rect;
            if star.clicked() {
                star_clicked = true;
                actions.push(if pinned {
                    Action::Unpin(c.id.clone())
                } else {
                    Action::Pin(c.id.clone())
                });
            }
        });
        ui.add(egui::Label::new(RichText::new(&path).size(11.0).color(p.muted)).truncate());
        // Keep the connection state visible; clicking anywhere on the card opens the cluster.
        match status {
            Some((color, text)) => super::pill(ui, text, color, p),
            None => super::pill(ui, "disconnected", p.muted, p),
        };
    });
    // Lift the card a little under the pointer.
    let response = inner
        .response
        .interact(egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    if response.clicked() && !star_clicked {
        let on_star = response
            .interact_pointer_pos()
            .is_some_and(|pos| star_rect.contains(pos));
        actions.push(match (on_star, pinned) {
            (false, _) => Action::Connect(c.id.clone()),
            (true, true) => Action::Unpin(c.id.clone()),
            (true, false) => Action::Pin(c.id.clone()),
        });
    }
    if ready || response.hovered() {
        let stroke = if ready {
            Stroke::new(1.5, p.tint(p.ok, p.card, 0.55))
        } else {
            Stroke::new(1.0, p.tint(p.text, p.border, 0.45))
        };
        ui.painter()
            .rect_stroke(inner.response.rect, radius::L, stroke, egui::StrokeKind::Inside);
    }
    response.context_menu(|ui| card_menu(ui, c, connected, pinned, actions));
}

/// Right-click menu on a catalog card.
fn card_menu(ui: &mut egui::Ui, c: &ClusterEntry, connected: bool, pinned: bool, actions: &mut Vec<Action>) {
    if ui.button("Change icon").clicked() {
        actions.push(Action::EditIcon(c.id.clone()));
        ui.close();
    }
    if ui.button("Edit kubeconfig").clicked() {
        actions.push(Action::EditKubeconfig(c.kubeconfig.clone()));
        ui.close();
    }
    if pinned {
        if ui.button("Remove from hotbar").clicked() {
            actions.push(Action::Unpin(c.id.clone()));
            ui.close();
        }
    } else if ui.button("Pin to hotbar").clicked() {
        actions.push(Action::Pin(c.id.clone()));
        ui.close();
    }
    if connected && ui.button("Disconnect").clicked() {
        actions.push(Action::Disconnect(c.id.clone()));
        ui.close();
    }
}

/// The dialog for changing one cluster's colour and picture. Open from a card or hotbar menu.
pub fn icon_editor(ctx: &egui::Context, app: &mut App, actions: &mut Vec<Action>) {
    let Some(id) = app.catalog_view.icon_editor.clone() else {
        return;
    };
    let Some(entry) = app.catalog.clusters.iter().find(|c| c.id == id).cloned() else {
        app.catalog_view.icon_editor = None;
        return;
    };
    let p = app.palette;
    let name = display_name(app, &entry);
    let current = app.settings.cluster_icons.get(&id).cloned().unwrap_or_default();
    let mut done = false;
    let modal = egui::Modal::new(egui::Id::unique("cluster-icon"))
        .frame(super::dialog_frame(&p))
        .backdrop_color(egui::Color32::from_black_alpha(150))
        .show(ctx, |ui| {
            ui.set_width(super::width::DIALOG - 80.0);
            // The avatar at its real size, with the name it belongs to.
            ui.horizontal(|ui| {
                cluster_avatar(ui, app, &id, &name, 72.0);
                ui.add_space(space::S);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = space::XXS;
                    ui.add(egui::Label::new(RichText::new(&name).size(super::text::L).semibold()).truncate())
                        .on_hover_text(&name);
                    ui.label(
                        RichText::new("Shown in the catalog and on the hotbar.")
                            .size(12.0)
                            .color(p.muted),
                    );
                });
            });
            ui.add_space(space::L);

            caption(ui, "COLOUR", &p);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(space::S, space::S);
                for hex in ICON_COLORS {
                    let selected = current.color.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(hex));
                    if swatch(ui, parse_hex(hex).unwrap_or(Color32::GRAY), selected, &p).clicked() {
                        actions.push(Action::SetClusterColor(id.clone(), Some(hex.to_string())));
                    }
                }
            });
            // A colour of its own sits apart from the presets, labelled, with its code shown.
            ui.add_space(space::M);
            let chosen = current.color.as_deref().and_then(parse_hex);
            let custom = chosen.filter(|c| !ICON_COLORS.iter().any(|h| parse_hex(h) == Some(*c)));
            let start = chosen.unwrap_or_else(|| theme::avatar_color(&name));
            let mut rgb = [start.r(), start.g(), start.b()];
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = space::M;
                let picker = ui
                    .scope(|ui| {
                        ui.spacing_mut().interact_size = egui::vec2(32.0, 32.0);
                        ui.color_edit_button_srgb(&mut rgb)
                    })
                    .inner
                    .on_hover_text("Pick any colour");
                if custom.is_some() {
                    ui.painter().rect_stroke(
                        picker.rect.expand(3.0),
                        radius::M,
                        Stroke::new(2.0, p.accent),
                        egui::StrokeKind::Outside,
                    );
                }
                if picker.changed() {
                    let hex = format!("#{:02X}{:02X}{:02X}", rgb[0], rgb[1], rgb[2]);
                    actions.push(Action::SetClusterColor(id.clone(), Some(hex)));
                }
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = space::XXS;
                    match (&current.color, custom) {
                        (Some(hex), Some(_)) => {
                            ui.label(RichText::new(format!("Custom {hex}")).size(13.0).semibold());
                            ui.label(
                                RichText::new("Click the swatch to change it.")
                                    .size(12.0)
                                    .color(p.muted),
                            );
                        }
                        _ => {
                            ui.label(RichText::new("Custom colour").size(13.0).semibold());
                            ui.label(
                                RichText::new("Click the swatch to pick any colour.")
                                    .size(12.0)
                                    .color(p.muted),
                            );
                        }
                    }
                });
            });
            ui.add_space(space::M);
            if ui.add(super::Button::new("Automatic colour", &p)).clicked() {
                actions.push(Action::SetClusterColor(id.clone(), None));
            }

            ui.add_space(space::L);
            caption(ui, "SYMBOL", &p);
            ui.label(
                RichText::new("Initials, the colour on its own, or a symbol on the colour.")
                    .size(12.0)
                    .color(p.muted),
            );
            ui.add_space(space::S);
            // A few rows of styles at a time: the rest scroll, so the dialog keeps its height.
            let marks_height = TILE * TILE_ROWS as f32 + space::S * (TILE_ROWS as f32 - 1.0);
            super::scroll_within(
                ui,
                0.0,
                egui::ScrollArea::vertical().max_height(marks_height),
                |area, ui| {
                    area.show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = egui::vec2(space::S, space::S);
                            let ink = avatar_ink(start, chosen.is_some());
                            for mark in [AvatarMark::Initials, AvatarMark::Plain] {
                                let selected = current.mark == mark;
                                if mark_tile(ui, start, ink, &mark, &name, selected, &p).clicked() {
                                    actions.push(Action::SetClusterMark(id.clone(), mark));
                                }
                            }
                            for (symbol, ..) in SYMBOLS {
                                let selected =
                                    matches!(&current.mark, AvatarMark::Symbol(saved) if saved.as_str() == symbol);
                                let mark = AvatarMark::Symbol(symbol.to_string());
                                if mark_tile(ui, start, ink, &mark, &name, selected, &p).clicked() {
                                    actions.push(Action::SetClusterMark(id.clone(), mark));
                                }
                            }
                        });
                    })
                },
            );

            ui.add_space(space::L);
            caption(ui, "PICTURE", &p);
            egui::Frame::new()
                .fill(p.tint(p.text, p.panel, 0.03))
                .stroke(Stroke::new(1.0, p.border))
                .corner_radius(radius::M)
                .inner_margin(super::margin(space::M))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = space::XXS;
                            ui.label(RichText::new("Use your own image").size(13.0).semibold());
                            ui.label(RichText::new("PNG or JPEG, scaled to fit.").size(12.0).color(p.muted));
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if super::tool_button(ui, "Upload", &p).clicked() {
                                actions.push(Action::PickClusterImage(id.clone()));
                            }
                            if current.image.is_some() && ui.add(super::Button::new("Remove", &p)).clicked() {
                                actions.push(Action::ClearClusterImage(id.clone()));
                            }
                        });
                    });
                });

            super::dialog_footer(ui, |ui| {
                if super::primary_button(ui, "Done", &p).clicked() {
                    done = true;
                }
            });
        });
    if done || modal.should_close() {
        app.catalog_view.icon_editor = None;
    }
}

fn caption(ui: &mut egui::Ui, text: &str, p: &Palette) {
    super::caption(ui, text, p);
    ui.add_space(space::XS);
}

/// One avatar style in the icon editor: drawn exactly as the avatar will look, ringed while it is
/// the chosen one.
fn mark_tile(
    ui: &mut egui::Ui,
    color: Color32,
    ink: Color32,
    mark: &AvatarMark,
    name: &str,
    selected: bool,
    p: &Palette,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(TILE, TILE), egui::Sense::click());
    paint_avatar(ui.painter(), rect, color, ink, mark, name);
    if selected {
        ui.painter().rect_stroke(
            rect.expand(3.0),
            radius::M,
            Stroke::new(2.0, p.accent),
            egui::StrokeKind::Outside,
        );
    } else if response.hovered() {
        ui.painter().rect_stroke(
            rect.expand(3.0),
            radius::M,
            Stroke::new(1.5, p.muted),
            egui::StrokeKind::Outside,
        );
    }
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(mark_label(mark))
}

/// A colour choice: a rounded tile in the colour, with a check and an accent ring when chosen.
fn swatch(ui: &mut egui::Ui, color: Color32, selected: bool, p: &Palette) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(32.0, 32.0), egui::Sense::click());
    let painter = ui.painter();
    painter.rect_filled(rect, radius::M, color);
    if selected {
        painter.rect_stroke(
            rect.expand(3.0),
            radius::M,
            Stroke::new(2.0, p.accent),
            egui::StrokeKind::Outside,
        );
        // Dark ticks on light colours, white on dark ones, so the check always reads.
        let bright = (0.2126 * color.r() as f32 + 0.7152 * color.g() as f32 + 0.0722 * color.b() as f32) > 150.0;
        let ink = if bright { Color32::from_gray(20) } else { Color32::WHITE };
        let c = rect.center();
        painter.line(
            vec![
                c + egui::vec2(-6.0, 0.5),
                c + egui::vec2(-2.0, 4.5),
                c + egui::vec2(6.0, -4.0),
            ],
            Stroke::new(2.0, ink),
        );
    } else if response.hovered() {
        painter.rect_stroke(
            rect.expand(3.0),
            radius::M,
            Stroke::new(1.5, p.muted),
            egui::StrokeKind::Outside,
        );
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn symbol_ids_and_labels_are_unique() {
        let mut ids: Vec<&str> = SYMBOLS.iter().map(|(id, ..)| *id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), SYMBOLS.len(), "two symbols share an id");

        let mut labels: Vec<&str> = SYMBOLS.iter().map(|(_, _, label)| *label).collect();
        labels.sort();
        labels.dedup();
        assert_eq!(labels.len(), SYMBOLS.len(), "two symbols share a label");
    }

    #[test]
    fn every_symbol_finds_its_icon_and_is_named() {
        for (id, icon, label) in SYMBOLS {
            assert_eq!(symbol_icon(id), Some(icon), "{id}");
            assert_eq!(mark_label(&AvatarMark::Symbol(id.to_string())), label, "{id}");
        }
        // A symbol saved by an older build that this one no longer has draws nothing, and says so.
        assert_eq!(symbol_icon("no-such-symbol"), None);
        assert_eq!(mark_label(&AvatarMark::Symbol("gone".into())), "Symbol");
        assert_eq!(mark_label(&AvatarMark::Initials), "Initials");
        assert_eq!(mark_label(&AvatarMark::Plain), "Plain colour");
    }
}
