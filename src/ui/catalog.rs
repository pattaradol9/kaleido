//! The hotbar on the far left and the cluster catalog page.

use eframe::egui::{self, Align, Align2, Color32, Layout, RichText, Stroke};

use super::{margin_xy, radius, space};

use crate::app::{Action, App, ConnState, Screen};
use crate::catalog::ClusterEntry;
use crate::settings::CatalogLayout;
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
    app.settings
        .cluster_names
        .get(&c.id)
        .cloned()
        .unwrap_or_else(|| c.context.clone())
}

fn parse_hex(hex: &str) -> Option<Color32> {
    let digits = hex.strip_prefix('#')?;
    if digits.len() != 6 {
        return None;
    }
    let v = u32::from_str_radix(digits, 16).ok()?;
    Some(Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8))
}

/// A cluster's avatar: its uploaded picture, else its chosen colour, else the default colour with
/// its initials. Used everywhere a cluster is shown with an icon.
pub fn cluster_avatar(ui: &mut egui::Ui, app: &App, id: &str, name: &str, size: f32) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::click());
    let corner = size * 0.24;
    if let Some(texture) = app.icon_textures.get(id) {
        egui::Image::new(texture).corner_radius(corner).paint_at(ui, rect);
        return response;
    }
    let chosen = app
        .settings
        .cluster_icons
        .get(id)
        .and_then(|icon| icon.color.as_deref())
        .and_then(parse_hex);
    let color = chosen.unwrap_or_else(|| theme::avatar_color(name));
    // Light colours need dark initials to stay readable.
    let bright = (0.2126 * color.r() as f32 + 0.7152 * color.g() as f32 + 0.0722 * color.b() as f32) > 150.0;
    let ink = if chosen.is_some() && bright {
        Color32::from_gray(20)
    } else {
        Color32::WHITE
    };
    let painter = ui.painter();
    painter.rect_filled(rect, corner, color);
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        theme::initials(name),
        egui::FontId::proportional(size * 0.4),
        ink,
    );
    response
}

/// The hotbar on the far left: the logo (to the catalog), pinned and connected clusters, and the
/// command palette and preferences at the bottom.
pub fn hotbar(root: &mut egui::Ui, app: &mut App, actions: &mut Vec<Action>) {
    let p = app.palette;
    egui::Panel::left("hotbar")
        .exact_size(64.0)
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
                egui::Image::new(&super::logo(ui.ctx()))
                    .paint_at(ui, egui::Rect::from_center_size(rect.center(), egui::vec2(30.0, 30.0)));
                logo.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Catalog"));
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
            });
        });
}

/// Pinned clusters, then connected ones that aren't pinned. The open one gets an accent ring.
fn clusters(ui: &mut egui::Ui, app: &App, p: &Palette, actions: &mut Vec<Action>) {
    let pinned = &app.settings.hotbar;
    let mut ids = pinned.clone();
    for id in app.clusters.keys() {
        if !ids.contains(id) {
            ids.push(id.clone());
        }
    }
    // Room for each avatar's ring (3 points out, 2 wide) with a gap between neighbours.
    let previous_spacing = ui.spacing().item_spacing.y;
    ui.spacing_mut().item_spacing.y = space::L;
    for id in ids {
        let Some(entry) = app.catalog.clusters.iter().find(|c| c.id == id) else {
            continue;
        };
        let name = display_name(app, entry);
        let active = matches!(&app.screen, Screen::Cluster(a) if *a == id);
        let r = cluster_avatar(ui, app, &id, &name, 36.0);
        r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &name));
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
            if ui.button("Change icon…").clicked() {
                actions.push(Action::EditIcon(id.clone()));
                ui.close();
            }
        });
    }
    ui.spacing_mut().item_spacing.y = previous_spacing;
}

pub fn show(root: &mut egui::Ui, app: &mut App, actions: &mut Vec<Action>) {
    let p = app.palette;
    egui::CentralPanel::default()
        .frame(
            egui::Frame::new()
                .fill(p.bg)
                .inner_margin(margin_xy(space::XXL, space::XL)),
        )
        .show(root, |ui| {
            let mut picked_layout = None;
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = space::XXS;
                    ui.label(RichText::new("Catalog").size(24.0).semibold());
                    let n = app.catalog.clusters.len();
                    let connected = app.clusters.len();
                    ui.label(
                        RichText::new(format!(
                            "{n} cluster{} from your kubeconfig files · {connected} connected",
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
                    let label = if reloading { "Reloading…" } else { "Reload" };
                    if ui
                        .add_enabled(!reloading, super::Button::new(label, &p).icon(super::Icon::Reload))
                        .clicked()
                    {
                        actions.push(Action::ReloadCatalog);
                    }
                    super::search_box(ui, &mut app.catalog_view.search, "Filter clusters", &p);
                    picked_layout = layout_switch(ui, app.settings.catalog_layout, &p);
                });
            });
            ui.add_space(space::L);
            if let Some(layout) = picked_layout {
                app.settings.catalog_layout = layout;
                app.settings.save();
            }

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
            match app.settings.catalog_layout {
                CatalogLayout::List => list(ui, app, &rows, &p, actions),
                layout => {
                    let card_w = if layout == CatalogLayout::Compact { 240.0 } else { 330.0 };
                    super::scroll_to_edge(ui, space::XXL, |ui| {
                        let gap = 16.0;
                        let per_row = ((ui.available_width() + gap) / (card_w + gap)).floor().max(1.0) as usize;
                        for chunk in rows.chunks(per_row) {
                            ui.horizontal_top(|ui| {
                                ui.spacing_mut().item_spacing.x = gap;
                                for c in chunk {
                                    if layout == CatalogLayout::Compact {
                                        compact_card(ui, app, c, card_w, &p, actions);
                                    } else {
                                        cluster_card(ui, app, c, card_w, &p, actions);
                                    }
                                }
                            });
                            ui.add_space(gap);
                        }
                    });
                }
            }
        });
}

/// The Cards / Compact / List switch. Returns the layout clicked, if any.
fn layout_switch(ui: &mut egui::Ui, current: CatalogLayout, p: &Palette) -> Option<CatalogLayout> {
    let mut picked = None;
    for (layout, label) in [
        (CatalogLayout::Cards, "Cards"),
        (CatalogLayout::Compact, "Compact"),
        (CatalogLayout::List, "List"),
    ] {
        if super::tab(ui, label, layout == current, p).clicked() && layout != current {
            picked = Some(layout);
        }
    }
    picked
}

fn cluster_card(ui: &mut egui::Ui, app: &App, c: &ClusterEntry, width: f32, p: &Palette, actions: &mut Vec<Action>) {
    let name = display_name(app, c);
    let status = status_of(app, &c.id, p);
    let pinned = app.settings.hotbar.contains(&c.id);
    // The card's click area is registered before its contents, so the buttons on it sit on top and
    // get their own clicks; anywhere else on the card connects with one click.
    let builder = egui::UiBuilder::new()
        .id_salt(("cluster-card", &c.id))
        .sense(egui::Sense::click());
    let response = ui
        .scope_builder(builder, |ui| {
            let hovered = ui.response().contains_pointer();
            let mut frame = super::card_frame(p);
            if hovered {
                frame = frame
                    .fill(p.tint(p.text, p.card, 0.03))
                    .stroke(Stroke::new(1.0, p.tint(p.accent, p.border, 0.55)));
            }
            frame.show(ui, |ui| {
                ui.vertical(|ui| card_body(ui, app, &name, c, status, pinned, width - 34.0, p, actions));
            });
        })
        .response;
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &name));
    if response.contains_pointer() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if response.clicked() {
        actions.push(Action::Connect(c.id.clone()));
    }
    response.context_menu(|ui| card_menu(ui, c, pinned, actions));
}

/// The compact card: avatar, name and status. Every action is in its right-click menu.
fn compact_card(ui: &mut egui::Ui, app: &App, c: &ClusterEntry, width: f32, p: &Palette, actions: &mut Vec<Action>) {
    let name = display_name(app, c);
    let status = status_of(app, &c.id, p);
    let pinned = app.settings.hotbar.contains(&c.id);
    let builder = egui::UiBuilder::new()
        .id_salt(("compact-card", &c.id))
        .sense(egui::Sense::click());
    let response = ui
        .scope_builder(builder, |ui| {
            let hovered = ui.response().contains_pointer();
            let mut frame = super::card_frame(p);
            if hovered {
                frame = frame
                    .fill(p.tint(p.text, p.card, 0.03))
                    .stroke(Stroke::new(1.0, p.tint(p.accent, p.border, 0.55)));
            }
            frame.show(ui, |ui| {
                ui.set_width(width - 32.0);
                ui.horizontal(|ui| {
                    cluster_avatar(ui, app, &c.id, &name, 36.0);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = space::XS;
                        ui.add(egui::Label::new(RichText::new(&name).semibold()).truncate());
                        match status {
                            Some((color, text)) => super::pill(ui, text, color, p),
                            None => super::pill(ui, "disconnected", p.muted, p),
                        };
                    });
                });
            });
        })
        .response;
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &name));
    if response.contains_pointer() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if response.clicked() {
        actions.push(Action::Connect(c.id.clone()));
    }
    response.context_menu(|ui| card_menu(ui, c, pinned, actions));
}

/// The table layout: one cluster per row.
fn list(ui: &mut egui::Ui, app: &App, rows: &[ClusterEntry], p: &Palette, actions: &mut Vec<Action>) {
    let headers = [
        ("Name", None),
        ("Server", None),
        ("Status", Some(130.0)),
        ("Kubeconfig", None),
        ("", Some(200.0)),
    ];
    super::data_table(ui, "catalog-list", &headers, rows.len(), p, |ui, row, col| {
        let c = &rows[row];
        let name = display_name(app, c);
        match col {
            0 => {
                ui.horizontal(|ui| {
                    cluster_avatar(ui, app, &c.id, &name, 24.0);
                    // The name connects, like the Connect button beside it.
                    if super::link(ui, &name, p) {
                        actions.push(Action::Connect(c.id.clone()));
                    }
                });
            }
            1 => {
                ui.add(egui::Label::new(RichText::new(&c.server).color(p.muted)).truncate());
            }
            2 => match status_of(app, &c.id, p) {
                Some((color, text)) => {
                    super::pill(ui, text, color, p);
                }
                None => {
                    super::pill(ui, "disconnected", p.muted, p);
                }
            },
            3 => {
                ui.add(
                    egui::Label::new(
                        RichText::new(c.kubeconfig.display().to_string())
                            .size(12.0)
                            .color(p.muted),
                    )
                    .truncate(),
                );
            }
            _ => {
                ui.horizontal(|ui| {
                    let connected = app.clusters.contains_key(&c.id);
                    let open = if connected { "Open" } else { "Connect" };
                    if super::small_button(ui, open, p).clicked() {
                        actions.push(Action::Connect(c.id.clone()));
                    }
                    let pinned = app.settings.hotbar.contains(&c.id);
                    let (icon, tip) = if pinned {
                        (super::Icon::StarFilled, "Unpin from hotbar")
                    } else {
                        (super::Icon::Star, "Pin to hotbar")
                    };
                    if super::icon_button(ui, icon, tip, p).clicked() {
                        actions.push(if pinned {
                            Action::Unpin(c.id.clone())
                        } else {
                            Action::Pin(c.id.clone())
                        });
                    }
                });
            }
        }
    });
}

/// Right-click menu on a catalog card.
fn card_menu(ui: &mut egui::Ui, c: &ClusterEntry, pinned: bool, actions: &mut Vec<Action>) {
    if ui.button("Change icon…").clicked() {
        actions.push(Action::EditIcon(c.id.clone()));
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
}

#[allow(clippy::too_many_arguments)]
fn card_body(
    ui: &mut egui::Ui,
    app: &App,
    name: &str,
    c: &ClusterEntry,
    status: Option<(egui::Color32, &'static str)>,
    pinned: bool,
    width: f32,
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    ui.set_width(width);
    ui.horizontal(|ui| {
        cluster_avatar(ui, app, &c.id, name, 42.0);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = space::XXS;
            ui.add(egui::Label::new(RichText::new(name).semibold().size(14.5)).truncate());
            ui.add(egui::Label::new(RichText::new(&c.server).color(p.muted).size(12.0)).truncate());
        });
    });
    ui.add_space(space::M);
    ui.horizontal(|ui| {
        match status {
            Some((color, text)) => super::pill(ui, text, color, p),
            None => super::pill(ui, "disconnected", p.muted, p),
        };
        if let Some(ns) = &c.namespace {
            ui.label(RichText::new(ns.to_string()).size(12.0).color(p.muted));
        }
    });
    ui.add_space(space::XS);
    ui.add(
        egui::Label::new(
            RichText::new(c.kubeconfig.display().to_string())
                .size(11.5)
                .color(p.muted),
        )
        .truncate(),
    );
    ui.add_space(space::M);
    ui.horizontal(|ui| {
        let open = if status.is_some() { "Open" } else { "Connect" };
        if super::primary_button(ui, open, p).clicked() {
            actions.push(Action::Connect(c.id.clone()));
        }
        if status.is_some() && super::tool_button(ui, "Disconnect", p).clicked() {
            actions.push(Action::Disconnect(c.id.clone()));
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let (icon, tip) = if pinned {
                (super::Icon::StarFilled, "Unpin from hotbar")
            } else {
                (super::Icon::Star, "Pin to hotbar")
            };
            if super::icon_button(ui, icon, tip, p).clicked() {
                actions.push(if pinned {
                    Action::Unpin(c.id.clone())
                } else {
                    Action::Pin(c.id.clone())
                });
            }
        });
    });
}

/// The window for changing one cluster's colour and picture. Open from a card or hotbar menu.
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
    let mut open = true;
    let mut done = false;
    egui::Window::new("Cluster icon")
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .show(ctx, |ui| {
            ui.set_width(340.0);
            ui.horizontal(|ui| {
                cluster_avatar(ui, app, &id, &name, 64.0);
                ui.vertical(|ui| {
                    ui.label(RichText::new(&name).semibold().size(15.0));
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
                    let selected = current.color.as_deref() == Some(hex);
                    if swatch(ui, parse_hex(hex).unwrap_or(Color32::GRAY), selected, &p).clicked() {
                        actions.push(Action::SetClusterColor(id.clone(), Some(hex.to_string())));
                    }
                }
            });
            ui.add_space(space::S);
            if super::small_button(ui, "Automatic colour", &p).clicked() {
                actions.push(Action::SetClusterColor(id.clone(), None));
            }
            ui.add_space(space::L);
            caption(ui, "PICTURE", &p);
            ui.horizontal(|ui| {
                if super::tool_button(ui, "Upload picture…", &p).clicked() {
                    actions.push(Action::PickClusterImage(id.clone()));
                }
                if current.image.is_some() && super::small_button(ui, "Remove picture", &p).clicked() {
                    actions.push(Action::ClearClusterImage(id.clone()));
                }
            });
            ui.add_space(space::XS);
            ui.label(
                RichText::new("PNG or JPEG. Scaled to fit the avatar.")
                    .size(12.0)
                    .color(p.muted),
            );
            ui.add_space(space::L);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if super::primary_button(ui, "Done", &p).clicked() {
                    done = true;
                }
            });
        });
    if !open || done {
        app.catalog_view.icon_editor = None;
    }
}

fn caption(ui: &mut egui::Ui, text: &str, p: &Palette) {
    ui.label(RichText::new(text).size(11.0).semibold().color(p.muted));
    ui.add_space(space::XS);
}

/// A colour choice: a filled dot, ringed when it is the current one.
fn swatch(ui: &mut egui::Ui, color: Color32, selected: bool, p: &Palette) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(28.0, 28.0), egui::Sense::click());
    ui.painter().circle_filled(rect.center(), 10.0, color);
    if selected {
        ui.painter()
            .circle_stroke(rect.center(), 13.0, Stroke::new(2.0, p.accent));
    } else if response.hovered() {
        ui.painter()
            .circle_stroke(rect.center(), 13.0, Stroke::new(1.5, p.muted));
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}
