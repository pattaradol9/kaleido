//! The cluster frame: sidebar, top bar, status bar, dock, details drawer and the routed page.

use super::margin;
use std::collections::{BTreeMap, BTreeSet};

use eframe::egui::{self, Align, Layout, Margin, RichText, Stroke};

use super::{margin_xy, size, space};
use crate::app::{Action, ClusterView, ConnState};
use crate::k8s::conn::{Connection, kind_key};
use crate::k8s::kinds::{self, CRD_KEY, CUSTOM, Entry, Page};
use crate::k8s::portforward::Forward;
use crate::k8s::util;
use crate::settings::Settings;
use crate::theme::Weight as _;
use crate::theme::{self, Palette};

pub fn show(
    root: &mut egui::Ui,
    view: &mut ClusterView,
    settings: &Settings,
    p: &Palette,
    forwards: &[Forward],
    update: &crate::update::State,
    actions: &mut Vec<Action>,
) {
    status_bar(root, view, p, forwards);

    let conn = match &view.state {
        ConnState::Ready(conn) => conn.clone(),
        ConnState::Connecting(_) => {
            centered_card(root, p, |ui| {
                ui.add(egui::Spinner::new().size(32.0).color(p.accent));
                ui.add_space(space::L);
                ui.label(
                    RichText::new(format!("Connecting to {}", view.entry.context))
                        .size(17.0)
                        .semibold(),
                );
                ui.add_space(space::XS);
                ui.label(RichText::new(&view.entry.server).color(p.muted));
            });
            return;
        }
        ConnState::Failed(err) => {
            let err = err.clone();
            centered_card(root, p, |ui| {
                ui.label(RichText::new("Couldn't connect").size(18.0).semibold().color(p.error));
                ui.add_space(space::XS);
                ui.label(RichText::new(&view.entry.context).color(p.muted));
                ui.add_space(space::M);
                egui::Frame::new()
                    .fill(p.terminal_bg)
                    .corner_radius(6)
                    .inner_margin(margin(space::M))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.add(egui::Label::new(RichText::new(&err).monospace().color(p.text)).wrap());
                    });
                ui.add_space(space::L);
                ui.horizontal(|ui| {
                    if super::primary_button(ui, "Reconnect", p).clicked() {
                        actions.push(Action::Connect(view.entry.id.clone()));
                    }
                    if super::tool_button(ui, "Close", p).clicked() {
                        actions.push(Action::Disconnect(view.entry.id.clone()));
                    }
                });
            });
            return;
        }
    };

    sidebar(root, view, &conn, settings, p, actions);
    top_bar(root, view, &conn, p, update, actions);
    // The details drawer floats over the page instead of taking width from it. It is measured before
    // the dock so it runs down to the status bar and stays above the dock, even when the dock is maximized.
    let content = root.available_rect_before_wrap();
    super::dock::show(root, view, settings, p, actions);
    root.ctx()
        .data_mut(|d| d.insert_temp(super::details::page_area_id(), content));

    egui::CentralPanel::default()
        .frame(egui::Frame::new().fill(p.bg).inner_margin(Margin {
            left: space::XL as i8,
            right: space::XL as i8,
            top: space::L as i8,
            bottom: space::L as i8,
        }))
        .show(root, |ui| match view.page.clone() {
            Page::ClusterOverview => super::overview::cluster(ui, view, &conn, p, actions),
            Page::WorkloadsOverview => super::overview::workloads(ui, view, &conn, p, actions),
            Page::Kind(key) => super::list::show(ui, view, &conn, &key, p, actions),
            Page::PortForwards => super::overview::forwards(
                ui,
                &view.entry.id,
                forwards,
                settings
                    .port_forwards
                    .get(&view.entry.id)
                    .map(Vec::as_slice)
                    .unwrap_or_default(),
                p,
                actions,
            ),
            Page::Traffic => super::network::show(ui, view, &conn, settings, p, actions),
            Page::HelmCharts => super::helm::charts(ui, view, &conn, settings, p, actions),
            Page::HelmReleases => super::helm::releases(ui, view, &conn, settings, p, actions),
            Page::IstioUpgrade => super::istio::show(ui, view, &conn, settings, p, actions),
        });
    if view.details.is_some() {
        super::details::drawer(root.ctx(), content, view, &conn, p, forwards, actions);
    }
    super::create::show(root.ctx(), view, &conn, p, actions);
}

fn centered_card(root: &mut egui::Ui, p: &Palette, add: impl FnOnce(&mut egui::Ui)) {
    egui::CentralPanel::default()
        .frame(egui::Frame::new().fill(p.bg))
        .show(root, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space((ui.available_height() * 0.28).max(40.0));
                ui.set_max_width(560.0);
                super::card_frame(p).inner_margin(margin(space::XXL)).show(ui, |ui| {
                    ui.set_width(500.0);
                    ui.vertical_centered(add);
                });
            });
        });
}

fn status_bar(root: &mut egui::Ui, view: &ClusterView, p: &Palette, forwards: &[Forward]) {
    egui::Panel::bottom("status-bar")
        .exact_size(size::STATUS_BAR)
        .frame(
            egui::Frame::new()
                .fill(p.sidebar)
                .inner_margin(margin_xy(space::L, 0.0)),
        )
        .show(root, |ui| {
            // A hairline on top, as between the other panels, rather than a darker band.
            let top = ui.max_rect().top();
            let span = ui.max_rect().x_range().expand(space::L);
            ui.painter().hline(span, top, Stroke::new(1.0, p.border));
            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = space::S;
                let item = |text: String| RichText::new(text).color(p.muted).size(11.5);
                let gap = |ui: &mut egui::Ui| ui.add_space(space::M);
                let (color, state) = match &view.state {
                    ConnState::Ready(_) => (p.ok, "Connected"),
                    ConnState::Connecting(_) => (p.pending, "Connecting"),
                    ConnState::Failed(_) => (p.error, "Disconnected"),
                };
                super::dot(ui, color);
                ui.label(item(format!("{state} to {}", view.entry.context)));
                if let ConnState::Ready(conn) = &view.state {
                    gap(ui);
                    ui.label(item(format!("Kubernetes {}", conn.server_version)));
                    gap(ui);
                    let (color, metrics) = match conn.metrics.read().unwrap().available {
                        Some(true) => (p.ok, "Metrics"),
                        Some(false) => (p.muted, "No metrics-server"),
                        None => (p.pending, "Metrics…"),
                    };
                    super::dot(ui, color);
                    ui.label(item(metrics.into()));
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = space::L;
                    if let Some(id) = option_env!("KALEIDO_BUILD_ID") {
                        ui.label(item(format!("Build {id}")));
                    }
                    ui.label(item(format!("v{}", env!("CARGO_PKG_VERSION"))));
                    let mine = forwards.iter().filter(|f| f.cluster_id == view.entry.id).count();
                    if mine > 0 {
                        ui.label(item(format!("{mine} port forward{}", if mine == 1 { "" } else { "s" })));
                    }
                    if !view.namespaces.is_empty() {
                        let ns: Vec<&str> = view.namespaces.iter().map(String::as_str).collect();
                        ui.label(item(format!("Namespaces: {}", ns.join(", "))));
                    }
                });
            });
        });
}

/// Custom resource kinds the cluster serves, by API group, as (plural, page).
fn custom_groups(conn: &Connection) -> BTreeMap<String, Vec<(String, Page)>> {
    let mut groups: BTreeMap<String, Vec<(String, Page)>> = BTreeMap::new();
    let Some(store) = conn.store(CRD_KEY) else {
        return groups;
    };
    for crd in store.list() {
        let group = util::str_at(&crd, "/spec/group").to_string();
        let key = kind_key(&group, util::str_at(&crd, "/spec/names/kind"));
        if conn.resource(&key).is_some() {
            let plural = util::str_at(&crd, "/spec/names/plural").to_string();
            groups.entry(group).or_default().push((plural, Page::Kind(key)));
        }
    }
    for kinds in groups.values_mut() {
        kinds.sort_by(|a, b| a.0.cmp(&b.0));
    }
    groups
}

/// One sidebar section with the pages this cluster serves.
struct NavSection {
    title: &'static str,
    icon: super::Icon,
    /// (label, page); a section whose only entry carries its own title is a single row.
    entries: Vec<(String, Page)>,
}

fn nav_sections(conn: &Connection, settings: &Settings) -> Vec<NavSection> {
    kinds::sidebar()
        .into_iter()
        .filter(|section| match section.title {
            "Helm" => settings.show_helm_menu,
            "Istio" => settings.show_istio_menu,
            "Cert Manager" => settings.show_cert_manager_menu,
            _ => true,
        })
        .map(|section| NavSection {
            title: section.title,
            icon: section.icon,
            entries: section
                .entries
                .iter()
                .filter_map(|e| match e {
                    Entry::Page(title, page) => Some((title.to_string(), page.clone())),
                    Entry::Kind(title, key) => conn
                        .resource(key)
                        .map(|_| (title.to_string(), Page::Kind(key.to_string()))),
                })
                .collect(),
        })
        .filter(|s| !s.entries.is_empty())
        .collect()
}

fn sidebar(
    root: &mut egui::Ui,
    view: &mut ClusterView,
    conn: &Connection,
    settings: &Settings,
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    // Narrow windows cap the sidebar so the page keeps most of the width.
    let max = (root.available_width() * 0.3).clamp(208.0, 360.0);
    egui::Panel::left("cluster-sidebar")
        .resizable(true)
        .default_size(248.0_f32.min(max))
        .size_range(208.0..=max)
        // egui's separator leaves a sub-pixel gap beside this panel; the edge line is drawn below.
        .show_separator_line(false)
        .frame(egui::Frame::new().fill(p.sidebar).inner_margin(Margin {
            left: space::M as i8,
            right: space::M as i8,
            top: space::L as i8,
            bottom: space::S as i8,
        }))
        .show(root, |ui| {
            let frame = ui.max_rect()
                + Margin {
                    left: space::M as i8,
                    right: space::M as i8,
                    top: space::L as i8,
                    bottom: space::S as i8,
                };
            ui.ctx().layer_painter(ui.layer_id()).vline(
                frame.right() - 0.5,
                frame.y_range(),
                Stroke::new(1.0, p.border),
            );
            cluster_header(ui, view, conn, settings, p);
            ui.add_space(space::L);
            let width = ui.available_width();
            let find = super::search_field(ui, &mut view.nav_filter, "Find a resource", width, p);
            let submitted = find.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            ui.add_space(space::M);

            let sections = nav_sections(conn, settings);
            // The bar sits this far inside the sidebar's edge line, rather than on it.
            super::scroll_to_edge(ui, space::M, |ui| {
                ui.spacing_mut().item_spacing.y = space::XXS;
                let needle = view.nav_filter.trim().to_lowercase();
                if !needle.is_empty() {
                    nav_matches(ui, view, conn, &sections, &needle, submitted, p, actions);
                    return;
                }
                for section in &sections {
                    if let [(label, page)] = section.entries.as_slice()
                        && label == section.title
                    {
                        let row = NavRow::new(label).icon(section.icon).selected(*page == view.page);
                        if row.show(ui, p).clicked() {
                            actions.push(Action::Navigate(page.clone()));
                        }
                        continue;
                    }
                    group(ui, view, section, p, actions);
                }
                custom_resources(ui, view, conn, p, actions);
            });
        });
}

/// The cluster's avatar, name and version, with a dot for the connection state.
fn cluster_header(ui: &mut egui::Ui, view: &ClusterView, conn: &Connection, settings: &Settings, p: &Palette) {
    let name = settings
        .cluster_names
        .get(&view.entry.id)
        .cloned()
        .unwrap_or(view.entry.context.clone());
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = space::M;
        let badge = avatar(ui, &name, 36.0);
        ui.painter().circle_filled(badge.rect.right_bottom(), 5.5, p.sidebar);
        ui.painter().circle_filled(badge.rect.right_bottom(), 3.8, p.ok);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = space::XXS;
            ui.add_space(space::XXS);
            ui.add(egui::Label::new(RichText::new(&name).semibold().size(14.0).color(p.text)).truncate());
            ui.label(
                RichText::new(format!("Kubernetes {}", conn.server_version))
                    .size(11.5)
                    .color(p.muted),
            );
        });
    });
}

/// Pages whose label or section matches `needle`, as a flat list. Enter opens the first.
#[allow(clippy::too_many_arguments)]
fn nav_matches(
    ui: &mut egui::Ui,
    view: &ClusterView,
    conn: &Connection,
    sections: &[NavSection],
    needle: &str,
    submitted: bool,
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    let mut matches: Vec<(String, &'static str, Page)> = sections
        .iter()
        .flat_map(|s| {
            s.entries
                .iter()
                .map(move |(label, page)| (label.clone(), s.title, page.clone()))
        })
        .collect();
    for kinds in custom_groups(conn).into_values() {
        matches.extend(kinds.into_iter().map(|(plural, page)| (plural, CUSTOM, page)));
    }
    matches
        .retain(|(label, section, _)| label.to_lowercase().contains(needle) || section.to_lowercase().contains(needle));
    if matches.is_empty() {
        ui.add_space(space::S);
        ui.label(RichText::new("No matching resource").color(p.muted));
        return;
    }
    if submitted {
        actions.push(Action::Navigate(matches[0].2.clone()));
    }
    for (label, section, page) in matches {
        let row = NavRow::new(&label).selected(page == view.page).note(section);
        if row.show(ui, p).clicked() {
            actions.push(Action::Navigate(page));
        }
    }
}

/// Whether a sidebar group is open. A group holding the current page opens by itself, unless the
/// user has collapsed it.
fn group_open(view: &ClusterView, key: &str, holds_page: bool) -> bool {
    view.expanded.contains(key) || (holds_page && !view.collapsed.contains(key))
}

/// Flips a group from `open`: closing it also records the collapse, so it stays closed.
fn toggle(view: &mut ClusterView, key: &str, open: bool) {
    if open {
        view.expanded.remove(key);
        view.collapsed.insert(key.to_string());
    } else {
        view.collapsed.remove(key);
        view.expanded.insert(key.to_string());
    }
}

fn group(ui: &mut egui::Ui, view: &mut ClusterView, section: &NavSection, p: &Palette, actions: &mut Vec<Action>) {
    let contains_page = section.entries.iter().any(|(_, page)| *page == view.page);
    let open = group_open(view, section.title, contains_page);
    let header = NavRow::new(section.title).icon(section.icon).chevron(open);
    if header.show(ui, p).clicked() {
        toggle(view, section.title, open);
    }
    if open {
        for (label, page) in &section.entries {
            // Traffic is the one page that is more than a list of resources: it captures live.
            let badge = if *page == Page::Traffic { "Live" } else { "" };
            let row = NavRow::new(label).depth(1).selected(*page == view.page).badge(badge);
            if row.show(ui, p).clicked() {
                actions.push(Action::Navigate(page.clone()));
            }
        }
        ui.add_space(space::XS);
    }
}

fn custom_resources(
    ui: &mut egui::Ui,
    view: &mut ClusterView,
    conn: &Connection,
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    if conn.resource(CRD_KEY).is_none() {
        return;
    }
    let groups = custom_groups(conn);
    let defs = Page::Kind(CRD_KEY.into());
    let in_section = view.page == defs || groups.values().flatten().any(|(_, pg)| *pg == view.page);
    let open = group_open(view, CUSTOM, in_section);
    if NavRow::new(CUSTOM)
        .icon(super::Icon::Diamond)
        .chevron(open)
        .show(ui, p)
        .clicked()
    {
        toggle(view, CUSTOM, open);
    }
    if !open {
        return;
    }
    if NavRow::new("Definitions")
        .depth(1)
        .selected(view.page == defs)
        .show(ui, p)
        .clicked()
    {
        actions.push(Action::Navigate(defs.clone()));
    }
    for (group, items) in groups {
        let key = format!("crd:{group}");
        let holds_page = items.iter().any(|(_, pg)| *pg == view.page);
        let gopen = group_open(view, &key, holds_page);
        if NavRow::new(&group).depth(1).chevron(gopen).show(ui, p).clicked() {
            toggle(view, &key, gopen);
        }
        if gopen {
            for (label, page) in items {
                if NavRow::new(&label)
                    .depth(2)
                    .selected(page == view.page)
                    .show(ui, p)
                    .clicked()
                {
                    actions.push(Action::Navigate(page.clone()));
                }
            }
        }
    }
}

/// One sidebar row: optional icon, label, and on the right a chevron (groups), a note, or an accent
/// badge that makes a feature stand out.
struct NavRow<'a> {
    label: &'a str,
    icon: Option<super::Icon>,
    depth: usize,
    selected: bool,
    chevron: Option<bool>,
    note: &'a str,
    badge: &'a str,
}

impl<'a> NavRow<'a> {
    fn new(label: &'a str) -> Self {
        Self {
            label,
            icon: None,
            depth: 0,
            selected: false,
            chevron: None,
            note: "",
            badge: "",
        }
    }

    fn icon(mut self, icon: super::Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    fn depth(mut self, depth: usize) -> Self {
        self.depth = depth;
        self
    }

    fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    fn chevron(mut self, open: bool) -> Self {
        self.chevron = Some(open);
        self
    }

    fn note(mut self, note: &'a str) -> Self {
        self.note = note;
        self
    }

    fn badge(mut self, badge: &'a str) -> Self {
        self.badge = badge;
        self
    }

    fn show(self, ui: &mut egui::Ui, p: &Palette) -> egui::Response {
        let (rect, response) =
            ui.allocate_exact_size(egui::vec2(ui.available_width(), size::NAV_ROW), egui::Sense::click());
        response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, self.label));
        let painter = ui.painter();
        let hovered = response.hovered();
        // The current page is a soft accent pill; there is no edge bar, the pill alone marks it.
        if self.selected {
            painter.rect_filled(rect, super::radius::M, p.tint(p.accent, p.sidebar, 0.15));
        } else if hovered {
            painter.rect_filled(rect, super::radius::M, p.tint(p.text, p.sidebar, 0.05));
        }
        if let Some(icon) = self.icon {
            icon.paint(
                painter,
                rect.left_center() + egui::vec2(space::L + 2.0, 0.0),
                super::glyph::SIZE,
                if self.selected { p.accent } else { p.muted },
            );
        }
        // Top-level labels leave room for the icon; children line up under them.
        let x = match self.depth {
            0 | 1 => 36.0,
            _ => 48.0,
        };
        let color = if self.selected || self.depth == 0 || hovered {
            p.text
        } else {
            p.muted
        };
        let family = if self.selected {
            theme::medium()
        } else {
            egui::FontFamily::Proportional
        };
        let font = egui::FontId::new(if self.depth == 0 { 13.5 } else { 13.0 }, family);
        let right_reserve = 40.0;
        let galley = painter.layout(self.label.to_string(), font, color, f32::INFINITY);
        let clip = egui::Rect::from_min_max(
            egui::pos2(rect.left() + x, rect.top()),
            egui::pos2(rect.right() - right_reserve, rect.bottom()),
        );
        painter.with_clip_rect(clip).galley(
            egui::pos2(rect.left() + x, rect.center().y - galley.size().y / 2.0),
            galley,
            color,
        );
        let right = rect.right_center() - egui::vec2(space::M, 0.0);
        if !self.badge.is_empty() {
            // A solid accent pill at the right edge, so the row reads as a call to look at it.
            let galley = painter.layout_no_wrap(
                self.badge.to_string(),
                egui::FontId::new(10.5, theme::medium()),
                p.on_accent,
            );
            let size = galley.size() + egui::vec2(12.0, 4.0);
            let pill = egui::Rect::from_center_size(right - egui::vec2(size.x / 2.0, 0.0), size);
            painter.rect_filled(pill, size.y / 2.0, p.accent);
            painter.galley(pill.center() - galley.size() / 2.0, galley, p.on_accent);
        } else if let Some(open) = self.chevron {
            let icon = if open {
                super::Icon::ChevronDown
            } else {
                super::Icon::ChevronRight
            };
            icon.paint(
                painter,
                right - egui::vec2(super::glyph::SIZE_S / 2.0, 0.0),
                super::glyph::SIZE_S,
                p.muted,
            );
        } else if !self.note.is_empty() {
            painter.text(
                right,
                egui::Align2::RIGHT_CENTER,
                self.note,
                egui::FontId::proportional(11.0),
                p.muted,
            );
        }
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    }
}

/// Sidebar section and page title for the breadcrumb.
fn page_location(page: &Page) -> (String, String) {
    let fixed = |section: &str, title: &str| (section.to_string(), title.to_string());
    match page {
        Page::ClusterOverview => fixed("Cluster", "Overview"),
        Page::WorkloadsOverview => fixed("Workloads", "Overview"),
        Page::PortForwards => fixed("Network", "Port Forwarding"),
        Page::Traffic => fixed("Network", "Traffic"),
        Page::HelmCharts => fixed("Helm", "Charts"),
        Page::HelmReleases => fixed("Helm", "Releases"),
        Page::IstioUpgrade => fixed("Istio", "Upgrade"),
        Page::Kind(key) => (kinds::section_of(page).to_string(), kinds::title_for(key)),
    }
}

/// The label of the top bar's update button, when there is an update to show.
fn update_label(update: &crate::update::State) -> Option<String> {
    use crate::update::State;
    match update {
        State::Available(r) => Some(format!("Update to {}", r.version)),
        State::Installing(r, _) => Some(format!("Installing {}…", r.version)),
        State::Installed(r, _) => Some(format!("Restart to {}", r.version)),
        _ => None,
    }
}

fn top_bar(
    root: &mut egui::Ui,
    view: &mut ClusterView,
    conn: &Connection,
    p: &Palette,
    update: &crate::update::State,
    actions: &mut Vec<Action>,
) {
    // Narrow windows get smaller pickers so the bar never overflows.
    let narrow = root.available_width() < 980.0;
    egui::Panel::top("cluster-topbar")
        .exact_size(size::TOP_BAR)
        .frame(egui::Frame::new().fill(p.bg).inner_margin(margin_xy(space::L, 0.0)))
        .show(root, |ui| {
            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = space::XS;
                ui.add_enabled_ui(!view.back.is_empty(), |ui| {
                    if super::icon_button(ui, super::Icon::ChevronLeft, "Back (Alt+Left)", p).clicked() {
                        actions.push(Action::Back);
                    }
                });
                ui.add_enabled_ui(!view.forward.is_empty(), |ui| {
                    if super::icon_button(ui, super::Icon::ChevronRight, "Forward (Alt+Right)", p).clicked() {
                        actions.push(Action::Forward);
                    }
                });
                ui.add_space(space::M);
                ui.spacing_mut().item_spacing.x = space::S;
                let (section, title) = page_location(&view.page);
                if section != title && !narrow {
                    ui.label(RichText::new(section).size(13.0).color(p.muted));
                    super::glyph::show(
                        ui,
                        super::Icon::ChevronRight,
                        super::glyph::SIZE_S,
                        p.muted.gamma_multiply(0.6),
                    );
                }
                // Same size as the rest of the interface; only the current page is bold.
                ui.label(RichText::new(title).size(13.0).semibold().color(p.text));

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = space::S;
                    create_menu(ui, narrow, p, actions);
                    if ui
                        .add(
                            super::Button::new("", p)
                                .icon(super::Icon::Terminal)
                                .name("Terminal")
                                .min_width(TOP_ACTION_WIDTH),
                        )
                        .on_hover_text("Open a terminal with this cluster's kubeconfig")
                        .clicked()
                    {
                        actions.push(Action::OpenTerminal);
                    }
                    if ui
                        .add(
                            super::Button::new("", p)
                                .icon(super::Icon::Network)
                                .name("Port Forwarding")
                                .min_width(TOP_ACTION_WIDTH),
                        )
                        .on_hover_text("Open Network → Port Forwarding")
                        .clicked()
                    {
                        actions.push(Action::Navigate(Page::PortForwards));
                    }
                    // Right to left, so this sits just left of Terminal. It appears only when there is an
                    // update to take, and opens About, where the update is installed.
                    if let Some(label) = update_label(update) {
                        let button = super::Button::new(&label, p).primary().icon(super::Icon::Reload);
                        if ui.add(button).on_hover_text("Open About to update Kaleido").clicked() {
                            actions.push(Action::ShowAbout);
                        }
                    }
                    let searchable = matches!(view.page, Page::Kind(_) | Page::HelmReleases | Page::HelmCharts);
                    if searchable {
                        let width = if narrow { 150.0 } else { 240.0 };
                        super::search_field(ui, &mut view.search, "Filter by name or label", width, p);
                    }
                    let namespaced = match &view.page {
                        Page::Kind(key) => conn.resource(key).is_some_and(|r| r.namespaced),
                        Page::WorkloadsOverview | Page::HelmReleases => true,
                        _ => false,
                    };
                    if namespaced {
                        namespace_picker(ui, view, conn, if narrow { 150.0 } else { 190.0 }, p);
                    }
                });
            });
        });
}

/// The top bar's Create button, which opens a menu of the two ways to make a resource.
fn create_menu(ui: &mut egui::Ui, _narrow: bool, p: &Palette, actions: &mut Vec<Action>) {
    let button = ui.add(
        super::Button::new("", p)
            .primary()
            .icon(super::Icon::Plus)
            .chevron()
            .name("Create")
            .min_width(TOP_ACTION_WIDTH),
    );
    egui::Popup::menu(&button)
        .align(egui::RectAlign::BOTTOM_END)
        .width(CREATE_MENU_WIDTH)
        .show(|ui| {
            let margin = ui.spacing().menu_margin;
            ui.set_width(CREATE_MENU_WIDTH - f32::from(margin.left) - f32::from(margin.right));
            ui.spacing_mut().item_spacing.y = space::XXS;
            let form = create_choice(
                ui,
                super::Icon::Sliders,
                "Smart form",
                "Fields that suggest what the cluster has",
                p,
            );
            if form.clicked() {
                actions.push(Action::CreateWithForm);
                ui.close();
            }
            let yaml = create_choice(
                ui,
                super::Icon::Terminal,
                "YAML editor",
                "Write the YAML yourself in the bottom panel",
                p,
            );
            if yaml.clicked() {
                actions.push(Action::Create);
                ui.close();
            }
        });
}

const CREATE_MENU_WIDTH: f32 = 290.0;
const TOP_ACTION_WIDTH: f32 = 52.0;

/// A menu row with an icon, a title and a line on what it does.
fn create_choice(ui: &mut egui::Ui, icon: super::Icon, title: &str, detail: &str, p: &Palette) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 46.0), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, title));
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let hovered = response.hovered();
        if hovered {
            painter.rect_filled(rect, super::radius::M, p.hover());
        }
        let color = if hovered { p.accent } else { p.muted };
        icon.paint(
            painter,
            egui::pos2(rect.left() + 18.0, rect.center().y),
            super::glyph::SIZE,
            color,
        );
        let left = rect.left() + 38.0;
        painter.text(
            egui::pos2(left, rect.center().y - 1.0),
            egui::Align2::LEFT_BOTTOM,
            title,
            egui::FontId::new(13.0, theme::medium()),
            p.text,
        );
        let mut job =
            egui::text::LayoutJob::simple_singleline(detail.to_string(), egui::FontId::proportional(11.5), p.muted);
        job.wrap = egui::text::TextWrapping::truncate_at_width(rect.right() - left - space::S);
        let galley = painter.layout_job(job);
        painter.galley(egui::pos2(left, rect.center().y + 2.0), galley, p.muted);
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub fn avatar(ui: &mut egui::Ui, name: &str, size: f32) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::click());
    paint_avatar(ui.painter(), rect, name);
    response
}

/// A rounded square in the cluster's colour with its initials.
pub fn paint_avatar(painter: &egui::Painter, rect: egui::Rect, name: &str) {
    let size = rect.height();
    painter.rect_filled(rect, size * 0.24, theme::avatar_color(name));
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        theme::initials(name),
        egui::FontId::new(size * 0.38, theme::semibold()),
        egui::Color32::WHITE,
    );
}

fn namespace_picker(ui: &mut egui::Ui, view: &mut ClusterView, conn: &Connection, width: f32, p: &Palette) {
    let label = match view.namespaces.len() {
        0 => "All namespaces".to_string(),
        1 => view.namespaces.iter().next().unwrap().clone(),
        n => format!("{n} namespaces"),
    };
    let filtered = !view.namespaces.is_empty();
    let response = super::select_field(ui, &label, width, filtered, p).on_hover_text("Namespaces to show");
    let opening = response.clicked();
    let menu_width = response.rect.width().max(NAMESPACE_MENU_WIDTH);
    let shown = egui::Popup::menu(&response)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .width(menu_width)
        .show(|ui| {
            // egui sizes a popup to its content after the first frame; pin the width, or the menu
            // narrows as the filter leaves fewer and shorter names.
            let margin = ui.spacing().menu_margin;
            ui.set_width(menu_width - f32::from(margin.left) - f32::from(margin.right));
            namespace_menu(ui, view, conn, opening, p)
        });
    // Each opening starts with an empty filter.
    if shown.is_none() {
        view.namespace_filter.clear();
    }
}

/// Width of the namespace menu, wider than its button so long names fit.
const NAMESPACE_MENU_WIDTH: f32 = 280.0;

/// Tallest the namespace menu's list gets before it scrolls.
const NAMESPACE_LIST_HEIGHT: f32 = 360.0;

/// The namespace menu: a filter, "All namespaces", then the starred namespaces and the rest, each
/// a checkbox row with a star that adds it to or removes it from the favorites.
fn namespace_menu(ui: &mut egui::Ui, view: &mut ClusterView, conn: &Connection, opening: bool, p: &Palette) {
    ui.spacing_mut().item_spacing.y = space::XXS;
    let width = ui.available_width();
    let filter = super::search_field(ui, &mut view.namespace_filter, "Filter namespaces…", width, p);
    if opening {
        filter.request_focus();
    }
    let needle = view.namespace_filter.trim().to_lowercase();
    let all = conn.namespaces();
    let matching = |ns: &&String| needle.is_empty() || ns.to_lowercase().contains(&needle);
    let favorites: Vec<&String> = all
        .iter()
        .filter(|ns| view.favorite_namespaces.contains(*ns))
        .filter(matching)
        .collect();
    let others: Vec<&String> = all
        .iter()
        .filter(|ns| !view.favorite_namespaces.contains(*ns))
        .filter(matching)
        .collect();
    // Enter in the filter shows just the first match, the quick way to switch to one namespace.
    if filter.lost_focus()
        && ui.input(|i| i.key_pressed(egui::Key::Enter))
        && let Some(first) = favorites.iter().chain(&others).next()
    {
        view.namespaces = BTreeSet::from([(*first).clone()]);
        ui.close();
    }

    menu_heading(ui, "Scope", p);
    if namespace_row(ui, "All namespaces", view.namespaces.is_empty(), None, p).toggled {
        view.namespaces.clear();
    }

    let mut toggle = None;
    let mut star = None;
    // While filtering, the list keeps the height the whole list had, so the menu doesn't shrink
    // and jump under the pointer with every letter typed.
    let full_height_id = egui::Id::new("namespace-menu-height").with(&view.entry.id);
    let full_height = ui.data(|d| d.get_temp::<f32>(full_height_id));
    // The scroll area itself stays configured the same either way: changing it as the first letter
    // is typed makes egui lay the menu out at another width for a frame.
    let list = egui::ScrollArea::vertical()
        .max_height(NAMESPACE_LIST_HEIGHT)
        .auto_shrink([false, true]);
    // The list sits inside the menu's own margin.
    let edge = f32::from(ui.spacing().menu_margin.right);
    let output = super::scroll_within(ui, edge, list, |list, ui| {
        list.show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = space::XXS;
            if let Some(height) = full_height
                && !needle.is_empty()
            {
                ui.set_min_height(height);
            }
            for (title, names, starred) in [("Favorites", &favorites, true), ("Namespaces", &others, false)] {
                if names.is_empty() {
                    continue;
                }
                menu_divider(ui, p);
                menu_heading(ui, title, p);
                for ns in names {
                    let row = namespace_row(ui, ns, view.namespaces.contains(*ns), Some(starred), p);
                    if row.toggled {
                        toggle = Some((*ns).clone());
                    }
                    if row.starred {
                        star = Some((*ns).clone());
                    }
                }
            }
            // The message sits in the middle of the list's space, not under the divider at its top.
            if all.is_empty() || (favorites.is_empty() && others.is_empty()) {
                let text = if all.is_empty() {
                    "Loading namespaces…"
                } else {
                    "No namespace matches"
                };
                let height = full_height.unwrap_or(NAMESPACE_LIST_HEIGHT / 2.0);
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width(), height),
                    egui::Layout::centered_and_justified(egui::Direction::TopDown),
                    |ui| {
                        ui.label(RichText::new(text).color(p.muted));
                    },
                );
            }
        })
    });
    if needle.is_empty() && !all.is_empty() {
        let height = output.inner_rect.height();
        ui.data_mut(|d| d.insert_temp(full_height_id, height));
    }
    if let Some(ns) = toggle
        && !view.namespaces.remove(&ns)
    {
        view.namespaces.insert(ns);
    }
    if let Some(ns) = star
        && !view.favorite_namespaces.remove(&ns)
    {
        view.favorite_namespaces.insert(ns);
    }
}

/// A small muted title over a group of menu rows.
fn menu_heading(ui: &mut egui::Ui, title: &str, p: &Palette) {
    ui.add_space(space::XS);
    ui.label(RichText::new(title).size(12.0).medium().color(p.muted));
    ui.add_space(space::XXS);
}

/// The hairline between groups of menu rows.
fn menu_divider(ui: &mut egui::Ui, p: &Palette) {
    ui.add_space(space::XS);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 1.0), egui::Sense::hover());
    ui.painter()
        .hline(rect.x_range(), rect.center().y, Stroke::new(1.0, p.border));
}

/// What a click on a [`namespace_row`] did.
struct RowClick {
    /// The row itself was clicked: flip its checkbox.
    toggled: bool,
    /// Its star was clicked: add it to the favorites or take it out.
    starred: bool,
}

/// A menu row that is a checkbox as a whole, with an optional star on the right: filled for a
/// favorite (`Some(true)`), an outline otherwise. Long names are cut with an ellipsis.
fn namespace_row(ui: &mut egui::Ui, name: &str, checked: bool, favorite: Option<bool>, p: &Palette) -> RowClick {
    const STAR: f32 = 24.0;
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), size::NAV_ROW), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Checkbox, true, checked, name));
    // Laid over the row after it, so a click on the star goes to the star alone.
    let star = favorite.map(|on| {
        let at = egui::Rect::from_center_size(
            egui::pos2(rect.right() - STAR / 2.0 - space::XS, rect.center().y),
            egui::vec2(STAR, STAR),
        );
        let response = ui.interact(at, ui.id().with(("namespace-star", name)), egui::Sense::click());
        let tip = if on {
            "Remove from favorites"
        } else {
            "Add to favorites"
        };
        response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, format!("{tip}: {name}")));
        (
            on,
            response
                .on_hover_text(tip)
                .on_hover_cursor(egui::CursorIcon::PointingHand),
        )
    });
    let star_hovered = star.as_ref().is_some_and(|(_, r)| r.hovered());
    let hovered = response.hovered() || star_hovered;
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        if hovered {
            painter.rect_filled(rect, super::radius::M, p.hover());
        }
        let check = super::paint_check_box(
            painter,
            rect.left() + space::S,
            rect.center().y,
            checked,
            response.hovered(),
            p,
        );
        let left = check.right() + space::S + space::XXS;
        let right = rect.right() - if star.is_some() { STAR + space::S } else { space::S };
        let font = if checked {
            egui::FontId::new(13.0, theme::medium())
        } else {
            egui::FontId::proportional(13.0)
        };
        let mut job = egui::text::LayoutJob::simple_singleline(name.to_string(), font, p.text);
        job.wrap.max_width = (right - left).max(20.0);
        job.wrap.max_rows = 1;
        job.wrap.break_anywhere = true;
        let galley = painter.layout_job(job);
        painter.galley(
            egui::pos2(left, rect.center().y - galley.size().y / 2.0),
            galley,
            p.text,
        );
        if let Some((on, response)) = &star {
            let (icon, color) = if *on {
                (super::Icon::StarFilled, p.warning)
            } else if response.hovered() {
                (super::Icon::Star, p.text)
            } else {
                (super::Icon::Star, p.muted.gamma_multiply(0.7))
            };
            icon.paint(painter, response.rect.center(), super::glyph::SIZE, color);
        }
    }
    let starred = star.as_ref().is_some_and(|(_, r)| r.clicked());
    RowClick {
        toggled: response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked(),
        starred,
    }
}
