//! Resource list pages: a sortable, searchable, multi-select table for any kind.

use std::collections::BTreeSet;
use std::sync::Arc;

use eframe::egui::{self, Align, Layout, RichText, Stroke};
use egui_extras::{Column, TableBuilder};
use kube::api::DynamicObject;

use super::{margin_xy, size, space};
use crate::app::{Action, ClusterView, ObjRef, Op};
use crate::k8s::columns::{self, Cell, Ctx, SortKey};
use crate::k8s::conn::{Connection, kind_key};
use crate::k8s::kinds::{self, CRD_KEY};
use crate::k8s::portforward::Target;
use crate::k8s::store::StoreState;
use crate::k8s::util::{self, Health};
use crate::theme::Palette;

#[derive(PartialEq, Clone)]
struct CacheKey {
    kind: String,
    revision: u64,
    metrics: Option<jiff::Timestamp>,
    search: String,
    namespaces: BTreeSet<String>,
    sort: (usize, bool),
    /// Ages change with time, so the cache also expires every few seconds.
    tick: i64,
}

pub struct Row {
    pub namespace: String,
    pub name: String,
    pub cells: Vec<Cell>,
    pub obj: Arc<DynamicObject>,
}

pub struct RowCache {
    key: CacheKey,
    pub titles: Vec<String>,
    pub widths: Vec<f32>,
    /// Columns whose values are all numbers; they are right-aligned.
    pub numeric: Vec<bool>,
    pub rows: Vec<Row>,
    pub total: usize,
}

/// The CRD that defines `key`, for custom resource printer columns.
fn crd_for(conn: &Connection, key: &str) -> Option<Arc<DynamicObject>> {
    if !key.contains('.') {
        return None;
    }
    let store = conn.store(CRD_KEY)?;
    store
        .list()
        .into_iter()
        .find(|crd| kind_key(util::str_at(crd, "/spec/group"), util::str_at(crd, "/spec/names/kind")) == key)
}

fn is_builtin(key: &str) -> bool {
    let group = key.split_once('.').map(|(_, g)| g).unwrap_or("");
    group.is_empty() || !group.contains('.') || group.ends_with(".k8s.io") || key == CRD_KEY
}

fn build(conn: &Connection, key: &str, view: &ClusterView, sort: (usize, bool), cache_key: CacheKey) -> RowCache {
    let info = conn.resource(key);
    let namespaced = info.is_some_and(|i| i.namespaced);
    let crd = if is_builtin(key) { None } else { crd_for(conn, key) };
    let cols = columns::columns_for(key, namespaced, crd.as_deref());
    let metrics = conn.metrics.read().unwrap();
    let ctx = Ctx { metrics: &metrics };
    let items = conn.store(key).map(|s| s.list()).unwrap_or_default();
    let total = items.len();
    let needle = view.search.trim().to_lowercase();

    let mut rows: Vec<Row> = items
        .into_iter()
        .filter(|o| !namespaced || view.namespaces.is_empty() || view.namespaces.contains(util::namespace(o)))
        .map(|o| Row {
            namespace: util::namespace(&o).to_string(),
            name: util::name(&o).to_string(),
            cells: cols.iter().map(|c| (c.value)(&o, &ctx)).collect(),
            obj: o,
        })
        .filter(|r| {
            needle.is_empty()
                || r.cells.iter().any(|c| c.text.to_lowercase().contains(&needle))
                || util::labels_text(&r.obj).to_lowercase().contains(&needle)
        })
        .collect();
    let (col, asc) = sort;
    if col < cols.len() {
        rows.sort_by(|a, b| {
            let ord = a.cells[col].sort.compare(&b.cells[col].sort);
            let ord = ord.then_with(|| a.name.cmp(&b.name));
            if asc { ord } else { ord.reverse() }
        });
    }
    // Times read as words ("8d", "1h30m"), so they stay left-aligned like text.
    let numeric = (0..cols.len())
        .map(|i| {
            if matches!(cols[i].title.as_str(), "Age" | "Last Seen" | "Last Schedule") {
                return false;
            }
            let mut filled = rows
                .iter()
                .map(|r| &r.cells[i])
                .filter(|c| !c.text.is_empty())
                .peekable();
            filled.peek().is_some() && filled.all(|c| matches!(c.sort, SortKey::Num(_)))
        })
        .collect();
    RowCache {
        key: cache_key,
        titles: cols.iter().map(|c| c.title.clone()).collect(),
        widths: cols.iter().map(|c| c.width).collect(),
        numeric,
        rows,
        total,
    }
}

pub fn show(
    ui: &mut egui::Ui,
    view: &mut ClusterView,
    conn: &Arc<Connection>,
    key: &str,
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    let Some(store) = conn.store(key) else {
        super::empty(ui, "Not available", &format!("This cluster does not serve {key}."), p);
        return;
    };
    let (revision, state) = {
        let snap = store.read();
        (snap.revision, snap.state.clone())
    };

    let default_sort = {
        let info = conn.resource(key);
        let cols = columns::columns_for(key, info.is_some_and(|i| i.namespaced), None);
        columns::default_sort(key, &cols)
    };
    let list = view.lists.entry(key.to_string()).or_default();
    // Name sorts ascending by default; other default columns keep their own direction.
    let sort = list.sort.unwrap_or(match default_sort {
        (0, _) => (0, true),
        other => other,
    });
    let cache_key = CacheKey {
        kind: key.to_string(),
        revision,
        metrics: conn.metrics.read().unwrap().updated,
        search: view.search.clone(),
        namespaces: view.namespaces.clone(),
        sort,
        tick: jiff::Timestamp::now().as_second() / 5,
    };
    let stale = view
        .lists
        .get(key)
        .and_then(|l| l.cache.as_ref())
        .is_none_or(|c| c.key != cache_key);
    if stale {
        let cache = build(conn, key, view, sort, cache_key);
        view.lists.get_mut(key).unwrap().cache = Some(cache);
    }

    let list = view.lists.get_mut(key).unwrap();
    let cache = list.cache.as_ref().unwrap();
    let hidden = list.hidden.get_or_insert_with(|| default_hidden(key));
    // Name (column 0) always shows; it stretches to fill the width the other columns leave.
    let mut visible: Vec<usize> = (0..cache.titles.len())
        .filter(|&i| i == 0 || !hidden.contains(&cache.titles[i]))
        .collect();
    // Columns that don't fit the window are left out, least useful first, rather than pushing
    // Status and Age off the right edge.
    let fixed = CHECK_WIDTH + MORE_WIDTH + NAME_MIN + 2.0 * space::S;
    let width_of = |cols: &[usize]| {
        fixed
            + cols
                .iter()
                .skip(1)
                .map(|&i| flex_width(cache.widths[i]).unwrap_or(cache.widths[i]) + space::S)
                .sum::<f32>()
    };
    let room = ui.available_width();
    let mut squeezed = 0;
    while width_of(&visible) > room {
        let Some(drop) = least_useful(&visible, &cache.titles) else {
            break;
        };
        visible.retain(|&i| i != drop);
        squeezed += 1;
    }

    // Toolbar: counts and watch state, or the bulk actions while rows are checked; columns on the right.
    let mut reset_widths = false;
    ui.horizontal(|ui| {
        ui.set_min_height(size::CONTROL);
        ui.spacing_mut().item_spacing.x = space::S;
        if list.checked.is_empty() {
            let shown = cache.rows.len();
            ui.label(RichText::new(shown.to_string()).strong().color(p.text));
            let rest = if shown == cache.total {
                if shown == 1 {
                    "item".to_string()
                } else {
                    "items".to_string()
                }
            } else {
                format!("of {} items", cache.total)
            };
            ui.label(RichText::new(rest).color(p.muted));
            ui.add_space(space::S);
            match &state {
                StoreState::Loading => {
                    ui.add(egui::Spinner::new().size(13.0).color(p.muted));
                    ui.label(RichText::new("Loading…").color(p.muted));
                }
                StoreState::Error(err) => {
                    super::dot(ui, p.error);
                    ui.add(egui::Label::new(RichText::new(err).color(p.error)).truncate());
                }
                StoreState::Ready => {
                    super::dot(ui, p.ok);
                    ui.label(RichText::new("Live").size(12.0).color(p.muted))
                        .on_hover_text("Updates arrive over the watch API");
                }
            }
        } else {
            let n = list.checked.len();
            ui.label(RichText::new(format!("{n} selected")).strong().color(p.accent));
            if super::tool_button(ui, "Clear", p).clicked() {
                list.checked.clear();
            }
            if super::danger_button(ui, "Delete", p).clicked() {
                let objs: Vec<ObjRef> = list
                    .checked
                    .iter()
                    .map(|(ns, name)| ObjRef::new(key, ns, name))
                    .collect();
                actions.push(Action::Confirm {
                    title: format!("Delete {n} {}?", kinds::title_for(key)),
                    message: "They are removed from the cluster. This can't be undone.".into(),
                    op: Op::Delete(objs),
                });
            }
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let label = if squeezed > 0 {
                format!("Columns  +{squeezed}")
            } else {
                "Columns".to_string()
            };
            let mut columns = ui.add(super::Button::new(label, p).icon(super::Icon::Lines));
            if squeezed > 0 {
                columns = columns.on_hover_text(format!(
                    "{squeezed} column{} hidden to fit the window",
                    if squeezed == 1 { "" } else { "s" }
                ));
            }
            egui::Popup::menu(&columns)
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .show(|ui| {
                    for title in cache.titles.iter().skip(1) {
                        let mut on = !hidden.contains(title);
                        if super::checkbox(ui, &mut on, title, p).changed() {
                            if on {
                                hidden.remove(title);
                            } else {
                                hidden.insert(title.clone());
                            }
                        }
                    }
                    ui.separator();
                    if ui.button("Reset column widths").clicked() {
                        reset_widths = true;
                    }
                });
        });
    });
    ui.add_space(space::M);

    if cache.rows.is_empty() && state != StoreState::Loading {
        let detail = if view.search.is_empty() {
            ""
        } else {
            "Nothing matches the search."
        };
        super::empty(ui, "No items", detail, p);
        return;
    }

    let selected = view.details.clone();
    let mut clicked = None;
    let mut toggled: Vec<((String, String), bool)> = Vec::new();
    let mut new_sort = None;
    let all_checked = !cache.rows.is_empty()
        && cache
            .rows
            .iter()
            .all(|r| list.checked.contains(&(r.namespace.clone(), r.name.clone())));
    let mut check_all = None;
    let mut hovered_row = None;
    let mut selected_row = None;

    // Rows are separated by hairlines rather than stripes; each cell paints its share of the line,
    // widened over the column gap.
    let gap = egui::vec2(space::XS, 0.0);
    let hairline = Stroke::new(1.0, p.border.gamma_multiply(0.7));
    let header_fill = p.tint(p.text, p.card, 0.035);
    super::card_frame(p)
        .inner_margin(margin_xy(space::S, 0.0))
        .show(ui, |ui| {
            // One band behind the whole header row, out to the card's edges; drawn here because the
            // table's scroll area would clip it to the cells.
            let inner = ui.max_rect();
            let band = egui::Rect::from_min_max(
                egui::pos2(inner.left() - space::S + 1.0, inner.top() + 1.0),
                egui::pos2(inner.right() + space::S - 1.0, inner.top() + size::TABLE_HEADER),
            );
            let r = super::CARD_RADIUS - 1;
            ui.painter().rect_filled(
                band,
                egui::CornerRadius {
                    nw: r,
                    ne: r,
                    sw: 0,
                    se: 0,
                },
                header_fill,
            );
            ui.painter()
                .hline(band.x_range(), band.bottom(), Stroke::new(1.0, p.border));
            // Row highlights go edge to edge of the card, behind the cells. egui_extras paints them
            // per cell, which stops short of the card's padding, so the table's own are turned off
            // and these two shapes are filled in once the hovered and selected rows are known.
            let body = egui::Rect::from_x_y_ranges(band.x_range(), (band.bottom() + 1.0)..=(inner.bottom() - 1.0));
            let hover_shape = ui.painter().add(egui::Shape::Noop);
            let select_shape = ui.painter().add(egui::Shape::Noop);
            let row_gap = ui.spacing().item_spacing.y;
            // Quiet table chrome: no column lines until a resize handle is hovered.
            let visuals = &mut ui.visuals_mut();
            visuals.widgets.noninteractive.bg_stroke = Stroke::NONE;
            visuals.widgets.hovered.bg_fill = egui::Color32::TRANSPARENT;
            egui::ScrollArea::horizontal()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    // Every data column keeps the width it is given or dragged to, so a drag follows the
                    // pointer. Slack goes to a spacer after the last column, not to Name, which would
                    // shrink as its neighbour grew and make the borders chase the mouse. Name starts
                    // out as wide as the slack the other columns leave.
                    let others: f32 = visible
                        .iter()
                        .skip(1)
                        .filter(|&&i| flex_width(cache.widths[i]).is_none())
                        .map(|&i| cache.widths[i].max(40.0) + space::S)
                        .sum();
                    // Name and the long free-text columns (event messages) split what is left.
                    let sharing = 1 + visible
                        .iter()
                        .skip(1)
                        .filter(|&&i| flex_width(cache.widths[i]).is_some())
                        .count();
                    let share = (ui.available_width() - CHECK_WIDTH - MORE_WIDTH - others - 2.0 * space::S)
                        / sharing as f32
                        - space::S;
                    let name_width = share.max(NAME_MIN);
                    let mut table = TableBuilder::new(ui)
                        .id_salt((key, visible.len()))
                        .striped(false)
                        .resizable(true)
                        .auto_shrink([false, false])
                        .sense(egui::Sense::click())
                        .cell_layout(Layout::left_to_right(Align::Center))
                        .column(Column::exact(CHECK_WIDTH).resizable(false));
                    for &i in &visible {
                        table = table.column(if i == 0 {
                            Column::initial(name_width).at_least(NAME_MIN).clip(true)
                        } else if let Some(min) = flex_width(cache.widths[i]) {
                            Column::initial(share.max(min)).at_least(min).clip(true)
                        } else {
                            Column::initial(cache.widths[i]).at_least(40.0).clip(true)
                        });
                    }
                    table = table.column(Column::remainder().at_least(MORE_WIDTH).resizable(false));
                    if reset_widths {
                        table.reset();
                    }

                    table
                        .header(size::TABLE_HEADER, |mut header| {
                            header.col(|ui| {
                                let mut on = all_checked;
                                if super::checkbox_centered(ui, &mut on, p).changed() {
                                    check_all = Some(on);
                                }
                            });
                            for &i in &visible {
                                let title = &cache.titles[i];
                                header.col(|ui| {
                                    let sorted = sort.0 == i;
                                    let arrow = match (sorted, sort.1) {
                                        (false, _) => "",
                                        (true, _) => "      ",
                                    };
                                    let text = RichText::new(format!("{}{arrow}", title.to_uppercase()))
                                        .strong()
                                        .size(11.0)
                                        .extra_letter_spacing(0.4)
                                        .color(if sorted { p.text } else { p.muted });
                                    let label =
                                        |ui: &mut egui::Ui| ui.add(egui::Label::new(text).sense(egui::Sense::click()));
                                    let response = if cache.numeric[i] {
                                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                            ui.add_space(space::M);
                                            label(ui)
                                        })
                                        .inner
                                    } else {
                                        label(ui)
                                    };
                                    if sorted {
                                        let icon = if sort.1 {
                                            super::Icon::ChevronUp
                                        } else {
                                            super::Icon::ChevronDown
                                        };
                                        let at = response.rect.right_center() - egui::vec2(super::glyph::SIZE_S, 0.0);
                                        icon.paint(ui.painter(), at, super::glyph::SIZE_S, p.text);
                                    }
                                    if response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                        new_sort = Some(if sorted { (i, !sort.1) } else { (i, true) });
                                    }
                                });
                            }
                            header.col(|_| {});
                        })
                        .body(|body| {
                            let last = cache.rows.len().saturating_sub(1);
                            body.rows(size::TABLE_ROW, cache.rows.len(), |mut row| {
                                let index = row.index();
                                let r = &cache.rows[index];
                                let id = (r.namespace.clone(), r.name.clone());
                                let is_selected = selected
                                    .as_ref()
                                    .is_some_and(|s| s.key == key && s.namespace == r.namespace && s.name == r.name);
                                let separator = |ui: &egui::Ui| {
                                    if index != last {
                                        let r = ui.max_rect().expand2(gap);
                                        ui.painter().hline(r.x_range(), r.bottom(), hairline);
                                    }
                                };
                                row.col(|ui| {
                                    separator(ui);
                                    let mut on = list.checked.contains(&id);
                                    if super::checkbox_centered(ui, &mut on, p).changed() {
                                        toggled.push((id.clone(), on));
                                    }
                                });
                                for &i in &visible {
                                    let cell = &r.cells[i];
                                    let title = cache.titles[i].as_str();
                                    row.col(|ui| {
                                        separator(ui);
                                        cell_contents(ui, cell, title, i == 0, cache.numeric[i], p);
                                    });
                                }
                                row.col(|ui| {
                                    separator(ui);
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        let more = super::more_button(ui, p);
                                        egui::Popup::menu(&more).show(|ui| object_menu(ui, conn, key, &r.obj, actions));
                                    });
                                });
                                let response = row.response();
                                // The row's band, from hairline to hairline.
                                let band = response.rect.expand2(egui::vec2(0.0, row_gap / 2.0));
                                if is_selected {
                                    selected_row = Some(band);
                                } else if response.contains_pointer() {
                                    hovered_row = Some(band);
                                }
                                if response.clicked() {
                                    clicked = Some(ObjRef::new(key, &r.namespace, &r.name));
                                }
                                response.context_menu(|ui| object_menu(ui, conn, key, &r.obj, actions));
                            });
                        });
                });
            let painter = ui.painter().with_clip_rect(body);
            let fill = |rect: egui::Rect| {
                // The last row's band meets the card's rounded corners.
                let r = if rect.bottom() >= body.bottom() - 1.0 {
                    super::CARD_RADIUS - 1
                } else {
                    0
                };
                egui::CornerRadius {
                    nw: 0,
                    ne: 0,
                    sw: r,
                    se: r,
                }
            };
            if let Some(rect) = hovered_row {
                let rect = egui::Rect::from_x_y_ranges(body.x_range(), rect.y_range());
                painter.set(
                    hover_shape,
                    egui::epaint::RectShape::filled(rect, fill(rect), p.tint(p.text, p.card, 0.045)),
                );
            }
            if let Some(rect) = selected_row {
                let rect = egui::Rect::from_x_y_ranges(body.x_range(), rect.y_range());
                let accent_bar = egui::Rect::from_min_size(rect.min, egui::vec2(3.0, rect.height()));
                painter.set(
                    select_shape,
                    egui::Shape::Vec(vec![
                        egui::epaint::RectShape::filled(rect, fill(rect), p.tint(p.accent, p.card, 0.14)).into(),
                        egui::epaint::RectShape::filled(accent_bar, 0, p.accent).into(),
                    ]),
                );
            }
        });

    if let Some(s) = new_sort {
        list.sort = Some(s);
    }
    if let Some(on) = check_all {
        if on {
            list.checked
                .extend(cache.rows.iter().map(|r| (r.namespace.clone(), r.name.clone())));
        } else {
            list.checked.clear();
        }
    }
    for (id, on) in toggled {
        if on {
            list.checked.insert(id);
        } else {
            list.checked.remove(&id);
        }
    }
    if let Some(obj) = clicked {
        if view.details.as_ref() == Some(&obj) {
            actions.push(Action::CloseDetails);
        } else {
            actions.push(Action::Select(obj));
        }
    }
}

const CHECK_WIDTH: f32 = 32.0;
/// Wide enough to keep the actions button clear of the floating scroll bar.
const MORE_WIDTH: f32 = 44.0;
const NAME_MIN: f32 = 220.0;

/// Columns that always stay when the window is too narrow for all of them.
const KEEP: &[&str] = &["Namespace", "Status", "Ready", "Age", "Last Seen"];

/// Columns at least this wide by default (long free text such as event messages) share the
/// leftover width with Name instead of having a fixed width.
const FLEX_FROM: f32 = 300.0;
const FLEX_MIN: f32 = 200.0;

/// The minimum width of a flexible column, or `None` for a fixed one.
fn flex_width(default: f32) -> Option<f32> {
    (default >= FLEX_FROM).then_some(FLEX_MIN)
}
/// Columns to leave out first when the window is too narrow, most expendable first.
const EXPENDABLE: &[&str] = &[
    "QoS",
    "Controlled By",
    "Node",
    "Selector",
    "Containers",
    "Restarts",
    "Memory",
    "CPU",
    "Conditions",
    "Labels",
];

/// The visible column to give up first: a known expendable one, else the rightmost that isn't
/// Name or one of [`KEEP`].
fn least_useful(visible: &[usize], titles: &[String]) -> Option<usize> {
    let droppable = |i: &&usize| **i != 0 && !KEEP.contains(&titles[**i].as_str());
    EXPENDABLE
        .iter()
        .find_map(|t| visible.iter().filter(droppable).find(|&&i| titles[i] == *t))
        .or_else(|| visible.iter().rfind(droppable))
        .copied()
}

/// One table cell: status pills, condition tags, right-aligned numbers, or plain text.
fn cell_contents(ui: &mut egui::Ui, cell: &Cell, title: &str, name: bool, numeric: bool, p: &Palette) {
    match cell.health {
        Some(h) if title == "Status" && !cell.text.is_empty() => {
            super::pill(ui, &cell.text, p.health(h), p);
            return;
        }
        _ => {}
    }
    if title == "Conditions" && !cell.text.is_empty() {
        // The cell's health belongs to the object, not to each condition: a missing "Available"
        // is the problem, not the "Progressing" that is there. So tags are green only when all is
        // well, and neutral otherwise.
        let color = if cell.health == Some(Health::Ok) { p.ok } else { p.muted };
        ui.spacing_mut().item_spacing.x = space::XS;
        for word in cell.text.split_whitespace() {
            super::tag(ui, word, color, p);
        }
        return;
    }
    let color = match (cell.health, title) {
        (Some(h), _) => p.health(h),
        (None, "Namespace" | "Age") => p.muted,
        _ => p.text,
    };
    let mut text = RichText::new(&cell.text).color(color);
    if name {
        text = text.size(13.5).strong();
    }
    let label = egui::Label::new(text).truncate().selectable(false);
    if numeric {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            // Keep right-aligned numbers off the next column's left-aligned text.
            ui.add_space(space::M);
            ui.add(label)
        });
    } else {
        ui.add(label);
    }
}

/// Columns hidden until the user turns them on, to keep the default table within one screen.
fn default_hidden(key: &str) -> BTreeSet<String> {
    let titles: &[&str] = match key {
        "Pod" => &["QoS"],
        "Service" => &["Selector"],
        "Node" => &["Taints"],
        "Event" => &["Source"],
        _ => &[],
    };
    titles.iter().map(|t| t.to_string()).collect()
}

/// The per-object action menu shared by list rows and the details drawer.
pub fn object_menu(ui: &mut egui::Ui, conn: &Connection, key: &str, obj: &DynamicObject, actions: &mut Vec<Action>) {
    let ns = util::namespace(obj).to_string();
    let name = util::name(obj).to_string();
    let obj_ref = ObjRef::new(key, &ns, &name);
    let info = conn.resource(key);
    let can = |verb: &str| info.is_some_and(|i| i.can(verb));

    if key == "Pod" {
        let containers: Vec<String> = util::arr_at(obj, "/spec/containers")
            .iter()
            .map(|c| util::vstr(c, "/name").to_string())
            .collect();
        container_items(
            ui,
            "Shell",
            &containers,
            |c| Action::OpenShell {
                namespace: ns.clone(),
                pod: name.clone(),
                container: c,
            },
            actions,
        );
        let mut all = containers.clone();
        all.extend(
            util::arr_at(obj, "/spec/initContainers")
                .iter()
                .map(|c| util::vstr(c, "/name").to_string()),
        );
        container_items(
            ui,
            "Logs",
            &all,
            |c| Action::OpenLogs {
                namespace: ns.clone(),
                pod: name.clone(),
                container: c,
            },
            actions,
        );
        let ports: Vec<u16> = util::arr_at(obj, "/spec/containers")
            .iter()
            .flat_map(|c| {
                util::varr(c, "/ports")
                    .iter()
                    .filter_map(|p| util::vi64(p, "/containerPort"))
            })
            .filter_map(|p| u16::try_from(p).ok())
            .collect();
        if !ports.is_empty() {
            ui.menu_button("Forward port", |ui| {
                for port in ports {
                    if ui.button(port.to_string()).clicked() {
                        actions.push(Action::ForwardDialog {
                            target: Target::Pod,
                            namespace: ns.clone(),
                            name: name.clone(),
                            port,
                        });
                        ui.close();
                    }
                }
            });
        }
        ui.separator();
    }
    if key == "Service" {
        let ports: Vec<u16> = util::arr_at(obj, "/spec/ports")
            .iter()
            .filter_map(|p| util::vi64(p, "/port"))
            .filter_map(|p| u16::try_from(p).ok())
            .collect();
        if !ports.is_empty() {
            ui.menu_button("Forward port", |ui| {
                for port in ports {
                    if ui.button(port.to_string()).clicked() {
                        actions.push(Action::ForwardDialog {
                            target: Target::Service,
                            namespace: ns.clone(),
                            name: name.clone(),
                            port,
                        });
                        ui.close();
                    }
                }
            });
            ui.separator();
        }
    }
    if kinds::is_scalable(key) && can("patch") && ui.button("Scale").clicked() {
        let replicas = util::i64_at(obj, "/spec/replicas").unwrap_or(1);
        actions.push(Action::ScaleDialog(obj_ref.clone(), replicas));
        ui.close();
    }
    if kinds::is_restartable(key) && can("patch") && ui.button("Restart").clicked() {
        actions.push(Action::Confirm {
            title: "Restart workload?".into(),
            message: format!(
                "Roll out new pods for {}. Existing pods are replaced gradually.",
                obj_ref.label()
            ),
            op: Op::Restart(obj_ref.clone()),
        });
        ui.close();
    }
    if key == "CronJob.batch" && can("patch") {
        if ui.button("Trigger").clicked() {
            actions.push(Action::Run(Op::TriggerCronJob(obj_ref.clone())));
            ui.close();
        }
        let suspended = util::get(obj, "/spec/suspend")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if ui.button(if suspended { "Resume" } else { "Suspend" }).clicked() {
            actions.push(Action::Run(Op::Suspend(obj_ref.clone(), !suspended)));
            ui.close();
        }
    }
    if key == "Node" && can("patch") {
        let cordoned = util::get(obj, "/spec/unschedulable")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if cordoned {
            if ui.button("Uncordon").clicked() {
                actions.push(Action::Run(Op::Uncordon(name.clone())));
                ui.close();
            }
        } else if ui.button("Cordon").clicked() {
            actions.push(Action::Run(Op::Cordon(name.clone())));
            ui.close();
        }
        if ui.button("Drain").clicked() {
            actions.push(Action::Confirm {
                title: format!("Drain node {name}?"),
                message: "The node is cordoned and its pods are evicted, except DaemonSet and mirror pods.".into(),
                op: Op::Drain(name.clone()),
            });
            ui.close();
        }
    }
    if ui.button("Edit YAML").clicked() {
        actions.push(Action::Edit(obj_ref.clone()));
        ui.close();
    }
    if can("delete")
        && ui
            .button(RichText::new("Delete").color(egui::Color32::from_rgb(232, 84, 84)))
            .clicked()
    {
        actions.push(Action::Confirm {
            title: format!("Delete {}?", obj_ref.key.split('.').next().unwrap_or("object")),
            message: format!("{} will be deleted. This cannot be undone.", obj_ref.label()),
            op: Op::Delete(vec![obj_ref.clone()]),
        });
        ui.close();
    }
}

fn container_items(
    ui: &mut egui::Ui,
    label: &str,
    containers: &[String],
    make: impl Fn(Option<String>) -> Action,
    actions: &mut Vec<Action>,
) {
    if containers.len() <= 1 {
        if ui.button(label).clicked() {
            actions.push(make(containers.first().cloned()));
            ui.close();
        }
        return;
    }
    ui.menu_button(label, |ui| {
        for c in containers {
            if ui.button(c).clicked() {
                actions.push(make(Some(c.clone())));
                ui.close();
            }
        }
    });
}
