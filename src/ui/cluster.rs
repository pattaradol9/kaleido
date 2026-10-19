//! The cluster frame: sidebar, top bar, status bar, dock, details drawer and the routed page.

use std::collections::BTreeMap;

use eframe::egui::{self, Align, Layout, Margin, RichText, Stroke};

use super::{margin_xy, size, space};
use crate::app::{Action, ClusterView, ConnState};
use crate::k8s::conn::{Connection, kind_key};
use crate::k8s::kinds::{self, CRD_KEY, CUSTOM, Entry, Page};
use crate::k8s::portforward::Forward;
use crate::k8s::util;
use crate::settings::Settings;
use crate::theme::{self, Palette};

pub fn show(
    root: &mut egui::Ui,
    view: &mut ClusterView,
    settings: &Settings,
    p: &Palette,
    forwards: &[Forward],
    actions: &mut Vec<Action>,
) {
    status_bar(root, view, p, forwards);

    let conn = match &view.state {
        ConnState::Ready(conn) => conn.clone(),
        ConnState::Connecting(_) => {
            centered_card(root, p, |ui| {
                ui.add(egui::Spinner::new().size(32.0).color(p.accent));
                ui.add_space(14.0);
                ui.label(
                    RichText::new(format!("Connecting to {}", view.entry.context))
                        .size(17.0)
                        .strong(),
                );
                ui.add_space(4.0);
                ui.label(RichText::new(&view.entry.server).color(p.muted));
            });
            return;
        }
        ConnState::Failed(err) => {
            let err = err.clone();
            centered_card(root, p, |ui| {
                ui.label(RichText::new("Couldn't connect").size(18.0).strong().color(p.error));
                ui.add_space(4.0);
                ui.label(RichText::new(&view.entry.context).color(p.muted));
                ui.add_space(12.0);
                egui::Frame::new()
                    .fill(p.terminal_bg)
                    .corner_radius(6)
                    .inner_margin(Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.add(egui::Label::new(RichText::new(&err).monospace().color(p.text)).wrap());
                    });
                ui.add_space(14.0);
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
    top_bar(root, view, &conn, p, actions);
    // The details drawer floats over the page instead of taking width from it. It is measured before
    // the dock so it runs down to the status bar and stays above the dock, even when the dock is maximized.
    let content = root.available_rect_before_wrap();
    super::dock::show(root, view, settings, p, actions);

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
            Page::PortForwards => super::overview::forwards(ui, &view.entry.id, forwards, p, actions),
            Page::HelmCharts => super::helm::charts(ui, view, &conn, settings, p, actions),
            Page::HelmReleases => super::helm::releases(ui, view, &conn, settings, p, actions),
        });
    if view.details.is_some() {
        super::details::drawer(root.ctx(), content, view, &conn, p, forwards, actions);
    }
}

fn centered_card(root: &mut egui::Ui, p: &Palette, add: impl FnOnce(&mut egui::Ui)) {
    egui::CentralPanel::default()
        .frame(egui::Frame::new().fill(p.bg))
        .show(root, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space((ui.available_height() * 0.28).max(40.0));
                ui.set_max_width(560.0);
                super::card_frame(p).inner_margin(Margin::same(28)).show(ui, |ui| {
                    ui.set_width(500.0);
                    ui.vertical_centered(add);
                });
            });
        });
}

fn status_bar(root: &mut egui::Ui, view: &ClusterView, p: &Palette, forwards: &[Forward]) {
    egui::Panel::bottom("status-bar")
        .exact_size(size::STATUS_BAR)
        .frame(egui::Frame::new().fill(p.hotbar).inner_margin(margin_xy(space::L, 0.0)))
        .show(root, |ui| {
            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let item = |text: String| RichText::new(text).color(p.muted).size(11.5);
                let gap = |ui: &mut egui::Ui| ui.add_space(12.0);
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
                    ui.spacing_mut().item_spacing.x = 18.0;
                    let mine = forwards.iter().filter(|f| f.cluster_id == view.entry.id).count();
                    if mine > 0 {
                        ui.label(item(format!(
                            "⬌  {mine} port forward{}",
                            if mine == 1 { "" } else { "s" }
                        )));
                    }
                    if !view.namespaces.is_empty() {
                        let ns: Vec<&str> = view.namespaces.iter().map(String::as_str).collect();
                        ui.label(item(format!("Namespaces: {}", ns.join(", "))));
                    }
                });
            });
        });
}

/// How many objects a kind's page lists, within the namespace filter. Only for kinds whose watch
/// already runs, so the sidebar never starts watches of its own.
fn page_count(conn: &Connection, page: &Page, view: &ClusterView) -> Option<usize> {
    let Page::Kind(key) = page else { return None };
    let store = conn.running_store(key)?;
    let snap = store.read();
    if snap.state == crate::k8s::store::StoreState::Loading && snap.items.is_empty() {
        return None;
    }
    let namespaced = conn.resource(key).is_some_and(|r| r.namespaced);
    Some(if namespaced && !view.namespaces.is_empty() {
        snap.items.keys().filter(|(ns, _)| view.namespaces.contains(ns)).count()
    } else {
        snap.items.len()
    })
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
    icon: &'static str,
    /// (label, page); a section whose only entry carries its own title is a single row.
    entries: Vec<(String, Page)>,
}

fn nav_sections(conn: &Connection) -> Vec<NavSection> {
    kinds::sidebar()
        .into_iter()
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

            let sections = nav_sections(conn);
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                let needle = view.nav_filter.trim().to_lowercase();
                if !needle.is_empty() {
                    nav_matches(ui, view, conn, &sections, &needle, submitted, p, actions);
                    return;
                }
                for section in &sections {
                    if let [(label, page)] = section.entries.as_slice()
                        && label == section.title
                    {
                        let count = page_count(conn, page, view);
                        let row = NavRow::new(label)
                            .icon(section.icon)
                            .selected(*page == view.page)
                            .count(count);
                        if row.show(ui, p).clicked() {
                            actions.push(Action::Navigate(page.clone()));
                        }
                        continue;
                    }
                    group(ui, view, conn, section, p, actions);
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
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.add_space(1.0);
            ui.add(egui::Label::new(RichText::new(&name).strong().size(14.0).color(p.text)).truncate());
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

fn group(
    ui: &mut egui::Ui,
    view: &mut ClusterView,
    conn: &Connection,
    section: &NavSection,
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    let contains_page = section.entries.iter().any(|(_, page)| *page == view.page);
    let open = group_open(view, section.title, contains_page);
    let header = NavRow::new(section.title).icon(section.icon).chevron(open);
    if header.show(ui, p).clicked() {
        toggle(view, section.title, open);
    }
    if open {
        for (label, page) in &section.entries {
            let count = page_count(conn, page, view);
            let row = NavRow::new(label).depth(1).selected(*page == view.page).count(count);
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
    if NavRow::new(CUSTOM).icon("⬣").chevron(open).show(ui, p).clicked() {
        toggle(view, CUSTOM, open);
    }
    if !open {
        return;
    }
    let count = page_count(conn, &defs, view);
    if NavRow::new("Definitions")
        .depth(1)
        .selected(view.page == defs)
        .count(count)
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
                let count = page_count(conn, &page, view);
                if NavRow::new(&label)
                    .depth(2)
                    .selected(page == view.page)
                    .count(count)
                    .show(ui, p)
                    .clicked()
                {
                    actions.push(Action::Navigate(page.clone()));
                }
            }
        }
    }
}

/// One sidebar row: optional icon, label, and on the right a chevron (groups), a count or a note.
struct NavRow<'a> {
    label: &'a str,
    icon: &'a str,
    depth: usize,
    selected: bool,
    chevron: Option<bool>,
    count: Option<usize>,
    note: &'a str,
}

impl<'a> NavRow<'a> {
    fn new(label: &'a str) -> Self {
        Self {
            label,
            icon: "",
            depth: 0,
            selected: false,
            chevron: None,
            count: None,
            note: "",
        }
    }

    fn icon(mut self, icon: &'a str) -> Self {
        self.icon = icon;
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

    fn count(mut self, count: Option<usize>) -> Self {
        self.count = count;
        self
    }

    fn note(mut self, note: &'a str) -> Self {
        self.note = note;
        self
    }

    fn show(self, ui: &mut egui::Ui, p: &Palette) -> egui::Response {
        let (rect, response) =
            ui.allocate_exact_size(egui::vec2(ui.available_width(), size::NAV_ROW), egui::Sense::click());
        response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, self.label));
        let painter = ui.painter();
        let hovered = response.hovered();
        if self.selected {
            painter.rect_filled(rect, super::radius::M, p.tint(p.accent, p.sidebar, 0.16));
            let bar = egui::Rect::from_min_size(
                rect.left_top() + egui::vec2(0.0, 7.0),
                egui::vec2(3.0, rect.height() - 14.0),
            );
            painter.rect_filled(bar, 1.5, p.accent);
        } else if hovered {
            painter.rect_filled(rect, super::radius::M, p.tint(p.text, p.sidebar, 0.05));
        }
        if !self.icon.is_empty() {
            painter.text(
                rect.left_center() + egui::vec2(space::L + 2.0, 0.0),
                egui::Align2::CENTER_CENTER,
                self.icon,
                egui::FontId::proportional(14.0),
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
        let font = egui::FontId::proportional(if self.depth == 0 { 13.5 } else { 13.0 });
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
        let right = rect.right_center() - egui::vec2(space::S + 2.0, 0.0);
        if let Some(open) = self.chevron {
            painter.text(
                right,
                egui::Align2::RIGHT_CENTER,
                if open { "⏷" } else { "⏵" },
                egui::FontId::proportional(10.0),
                p.muted,
            );
        } else if let Some(count) = self.count {
            painter.text(
                right,
                egui::Align2::RIGHT_CENTER,
                count.to_string(),
                egui::FontId::proportional(11.5),
                if self.selected { p.accent } else { p.muted },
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
        Page::HelmCharts => fixed("Helm", "Charts"),
        Page::HelmReleases => fixed("Helm", "Releases"),
        Page::Kind(key) => (kinds::section_of(page).to_string(), kinds::title_for(key)),
    }
}

fn top_bar(root: &mut egui::Ui, view: &mut ClusterView, conn: &Connection, p: &Palette, actions: &mut Vec<Action>) {
    // Narrow windows get smaller pickers so the bar never overflows.
    let narrow = root.available_width() < 980.0;
    egui::Panel::top("cluster-topbar")
        .exact_size(size::TOP_BAR)
        .frame(egui::Frame::new().fill(p.bg).inner_margin(margin_xy(space::L, 0.0)))
        .show(root, |ui| {
            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = space::XS;
                ui.add_enabled_ui(!view.back.is_empty(), |ui| {
                    if super::icon_button(ui, "⏴", "Back (Alt+Left)", p).clicked() {
                        actions.push(Action::Back);
                    }
                });
                ui.add_enabled_ui(!view.forward.is_empty(), |ui| {
                    if super::icon_button(ui, "⏵", "Forward (Alt+Right)", p).clicked() {
                        actions.push(Action::Forward);
                    }
                });
                ui.add_space(space::M);
                ui.spacing_mut().item_spacing.x = space::S;
                let (section, title) = page_location(&view.page);
                if section != title && !narrow {
                    ui.label(RichText::new(section).size(13.0).color(p.muted));
                    ui.label(RichText::new("›").size(14.0).color(p.muted.gamma_multiply(0.6)));
                }
                ui.label(RichText::new(title).size(17.0).strong().color(p.text));

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = space::S;
                    let create = if narrow { "✚" } else { "✚  Create" };
                    if super::primary_button(ui, create, p)
                        .on_hover_text("Create resources from YAML")
                        .clicked()
                    {
                        actions.push(Action::Create);
                    }
                    if super::icon_button(ui, ">_", "Open a terminal with this cluster's kubeconfig", p).clicked() {
                        actions.push(Action::OpenTerminal);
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
        egui::FontId::proportional(size * 0.4),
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
    egui::Popup::menu(&response)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .width(response.rect.width())
        .show(|ui| {
            if ui
                .selectable_label(view.namespaces.is_empty(), "All namespaces")
                .clicked()
            {
                view.namespaces.clear();
            }
            ui.separator();
            let all = conn.namespaces();
            if all.is_empty() {
                ui.label(RichText::new("Loading namespaces…").color(p.muted));
            }
            egui::ScrollArea::vertical().max_height(380.0).show(ui, |ui| {
                for ns in all {
                    let mut on = view.namespaces.contains(&ns);
                    if super::checkbox(ui, &mut on, &ns, p).changed() {
                        if on {
                            view.namespaces.insert(ns);
                        } else {
                            view.namespaces.remove(&ns);
                        }
                    }
                }
            });
        });
}
