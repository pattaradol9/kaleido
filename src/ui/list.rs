//! Resource list pages: a sortable, searchable, multi-select table for any kind.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use eframe::egui::{self, Align, Layout, RichText, Stroke};
use egui_extras::{Column, TableBuilder};
use kube::api::DynamicObject;

use super::{radius, size, space};
use crate::app::{Action, ClusterView, ObjRef, Op};
use crate::k8s::columns::{self, Cell, Ctx, SortKey};
use crate::k8s::conn::{Connection, kind_key};
use crate::k8s::kinds::{self, CRD_KEY};
use crate::k8s::observe::Scope;
use crate::k8s::portforward::Target;
use crate::k8s::store::StoreState;
use crate::k8s::util::{self, Health};
use crate::theme::Palette;
use crate::theme::Weight as _;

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
    /// The titles upper-cased once at build, for the header row and its width measurements.
    pub headers: Vec<String>,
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

fn build(conn: &Connection, key: &str, view: &ClusterView, sort: (usize, bool), cache_key: CacheKey) -> RowCache {
    let info = conn.resource(key);
    let namespaced = info.is_some_and(|i| i.namespaced);
    let crd = if columns::has_own_columns(key) {
        None
    } else {
        crd_for(conn, key)
    };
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
        headers: cols.iter().map(|c| c.title.to_uppercase()).collect(),
        widths: cols.iter().map(|c| c.width).collect(),
        numeric,
        rows,
        total,
    }
}

fn access_message(state: &StoreState, key: &str, namespaced: bool, has_cached: bool) -> Option<(&'static str, String)> {
    let StoreState::AccessDenied {
        operation,
        unauthorized,
        ..
    } = state
    else {
        return None;
    };
    let scope = if namespaced { " cluster-wide" } else { "" };
    let (title, mut message) = if *unauthorized {
        (
            "Authentication required",
            format!("Kubernetes did not authenticate the request to {operation} {key}{scope}. Check your credentials."),
        )
    } else {
        (
            "Access denied",
            format!("You do not have permission to {operation} {key}{scope}. Ask a cluster administrator for access."),
        )
    };
    if namespaced && !*unauthorized {
        message.push_str(" Access within individual namespaces may differ.");
    }
    if has_cached {
        message.push_str(" Previously received data may be stale.");
    }
    Some((title, message))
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

    let list = view.lists.entry(key.to_string()).or_default();
    // Checked rows whose objects are gone (deleted, here or elsewhere) are let go, so the bulk
    // actions never count or act on what no longer exists.
    if !list.checked.is_empty() && state == StoreState::Ready {
        let snap = store.read();
        list.checked.retain(|id| snap.items.contains_key(id));
    }
    // Name sorts ascending by default; other default columns keep their own direction. Only Events
    // sort by anything else, and they alone need their columns built to answer — the other kinds
    // pay nothing, and a kind the user has sorted pays nothing at all.
    let sort = list.sort.unwrap_or_else(|| {
        if key == "Event" {
            let info = conn.resource(key);
            let cols = columns::columns_for(key, info.is_some_and(|i| i.namespaced), None);
            match columns::default_sort(key, &cols) {
                (0, _) => (0, true),
                other => other,
            }
        } else {
            (0, true)
        }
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
    // Name (column 0) always shows, and stretches to fill the width the other columns leave —
    // until a drag fixes it at the width it had, like every other column.
    let visible: Vec<usize> = (0..cache.titles.len())
        .filter(|&i| i == 0 || !hidden.contains(&cache.titles[i]))
        .collect();
    // Widths the user dragged columns to, by title. They are kept with the app's other state, so
    // they survive a restart. Only a column a border was dragged across holds a width of its own;
    // the rest stretch and give way, so the table always tries to span the card again.
    let widths_id = egui::Id::new(("kaleido-column-widths", key));
    let mut user: BTreeMap<String, f32> = ui.data_mut(|d| d.get_persisted(widths_id)).unwrap_or_default();

    if let Some((title, message)) = access_message(
        &state,
        key,
        conn.resource(key).is_some_and(|i| i.namespaced),
        cache.total > 0,
    ) {
        if cache.rows.is_empty() {
            super::empty(ui, title, &message, p);
            return;
        }
        if let StoreState::AccessDenied { detail, .. } = &state {
            ui.label(RichText::new(format!("{title}: {message}")).color(p.error))
                .on_hover_text(detail);
        }
        ui.add_space(space::S);
    }

    // Toolbar: counts and watch state, or the bulk actions while rows are checked; columns on the right.
    let mut reset_widths = false;
    let can_patch = conn.resource(key).is_some_and(|i| i.can("patch"));
    ui.horizontal(|ui| {
        ui.set_min_height(size::CONTROL);
        ui.spacing_mut().item_spacing.x = space::S;
        if list.checked.is_empty() {
            let shown = cache.rows.len();
            ui.label(RichText::new(shown.to_string()).semibold().color(p.text));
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
                    ui.add(egui::Label::new(RichText::new("Updates interrupted; retrying…").color(p.error)).truncate())
                        .on_hover_text(format!(
                            "{err}\nShowing the last received data. Retrying automatically."
                        ));
                }
                StoreState::AccessDenied { .. } => {
                    super::dot(ui, p.error);
                    ui.label(RichText::new("Access unavailable").color(p.error));
                }
                StoreState::Ready => {
                    super::dot(ui, p.ok);
                    ui.label(RichText::new("Live").size(12.0).color(p.muted))
                        .on_hover_text("Updates arrive over the watch API");
                }
            }
        } else {
            let n = list.checked.len();
            ui.label(RichText::new(format!("{n} selected")).semibold().color(p.accent));
            if super::tool_button(ui, "Clear", p).clicked() {
                list.checked.clear();
            }
            if can_patch && kinds::is_restartable(key) && super::tool_button(ui, "Rollout restart", p).clicked() {
                let objs: Vec<ObjRef> = list
                    .checked
                    .iter()
                    .map(|(ns, name)| ObjRef::new(key, ns, name))
                    .collect();
                // One checked row is asked about, and reported, as a single workload.
                actions.push(match objs.as_slice() {
                    [one] => Action::Confirm {
                        title: "Restart workload?".into(),
                        message: format!(
                            "Roll out new pods for {}. Existing pods are replaced gradually.",
                            one.label()
                        ),
                        op: Op::Restart(one.clone()),
                    },
                    _ => Action::Confirm {
                        title: format!("Restart {n} {}?", kinds::title_for(key)),
                        message: "Each one rolls out new pods. Existing pods are replaced gradually.".to_string(),
                        op: Op::RestartMany(objs),
                    },
                });
            }
            if can_patch && kinds::is_scalable(key) && super::tool_button(ui, "Scale", p).clicked() {
                let objs: Vec<ObjRef> = list
                    .checked
                    .iter()
                    .map(|(ns, name)| ObjRef::new(key, ns, name))
                    .collect();
                // Starts from the first selected workload's replicas; the dialog can change it.
                let start = list
                    .checked
                    .iter()
                    .next()
                    .and_then(|id| {
                        store
                            .read()
                            .items
                            .get(id)
                            .and_then(|o| util::i64_at(o, "/spec/replicas"))
                    })
                    .unwrap_or(1);
                actions.push(Action::ScaleDialog(objs, start));
            }
            if super::danger_button(ui, "Delete", p).clicked() {
                let objs: Vec<ObjRef> = list
                    .checked
                    .iter()
                    .map(|(ns, name)| ObjRef::new(key, ns, name))
                    .collect();
                // Several objects are listed in the dialog. One is named in its text, as it may be
                // a row the search or the namespace filter has since taken out of view.
                let (title, message) = match objs.as_slice() {
                    [one] => (
                        format!("Delete {}?", one.key.split('.').next().unwrap_or("object")),
                        format!("{} will be deleted. This cannot be undone.", one.label()),
                    ),
                    _ => (
                        format!("Delete {n} {}?", kinds::title_for(key)),
                        "They are removed from the cluster. This can't be undone.".to_string(),
                    ),
                };
                actions.push(Action::Confirm {
                    title,
                    message,
                    op: Op::Delete(objs),
                });
            }
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let columns = ui.add(super::Button::new("Columns", p).icon(super::Icon::Lines));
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
        let searching = !view.search.trim().is_empty();
        let detail = if searching {
            "Try a different search or check the selected namespaces."
        } else {
            "There are no items to display in this view."
        };
        let icon = if searching {
            super::Icon::Search
        } else {
            super::Icon::Layers
        };
        super::empty_with_icon(ui, "No items", detail, icon, p);
        return;
    }

    let selected = view.details.clone();
    let mut clicked = None;
    let mut toggled: Vec<((String, String), bool)> = Vec::new();
    let mut new_sort = None;
    // Fewer checked than shown means not all are: the common case, answered without building a
    // key per row every frame.
    let all_checked = !cache.rows.is_empty()
        && list.checked.len() >= cache.rows.len()
        && cache
            .rows
            .iter()
            .all(|r| list.checked.contains(&(r.namespace.clone(), r.name.clone())));
    let mut check_all = None;
    let mut hovered_row = None;
    let mut selected_row = None;

    // Rows are separated by hairlines rather than stripes. Each line is painted once per row, across
    // the whole card, because a cell's painter is clipped to the cell and left gaps at every column.
    let mut separators: Vec<f32> = Vec::new();
    let hairline = Stroke::new(1.0, p.border.gamma_multiply(0.7));
    let header_fill = p.tint(p.text, p.card, 0.035);
    // The table's scroll bar sits the standard gap inside the card's border, like every other scroll bar.
    super::card_frame(p)
        .inner_margin(egui::Margin {
            left: space::S as i8,
            right: super::SCROLL_GAP as i8,
            top: 0,
            bottom: 0,
        })
        .show(ui, |ui| {
            // One band behind the whole header row, out to the card's edges; drawn here because the
            // table's scroll area would clip it to the cells.
            let inner = ui.max_rect();
            let band = egui::Rect::from_min_max(
                egui::pos2(inner.left() - space::S + 1.0, inner.top() + 1.0),
                egui::pos2(
                    inner.right() + super::SCROLL_GAP - 1.0,
                    inner.top() + size::TABLE_HEADER,
                ),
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
            let lines_shape = ui.painter().add(egui::Shape::Noop);
            let row_gap = ui.spacing().item_spacing.y;
            // Quiet table chrome: no column lines until a resize handle is hovered.
            let visuals = &mut ui.visuals_mut();
            visuals.widgets.noninteractive.bg_stroke = Stroke::NONE;
            visuals.widgets.hovered.bg_fill = egui::Color32::TRANSPARENT;
            // Filled in while the table is laid out, for the handles drawn over it afterwards.
            let mut edges: Vec<(usize, f32)> = Vec::new();
            let mut col_widths: Vec<(usize, f32)> = Vec::new();
            let header_mins: Vec<f32> = (0..cache.titles.len())
                .map(|i| header_min(ui, &cache.headers[i]))
                .collect();
            egui::ScrollArea::horizontal()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    // The table spans the card, and only overflows into the card's scroll bar when
                    // even its columns' least readable widths cannot fit. Name, Namespace and the
                    // long free-text columns (event messages) share what is left, in proportion to
                    // their weights, recomputed every frame so a resized window never leaves a gap;
                    // the other columns give width back when the card runs short, and keep the
                    // width the user dragged them to.
                    let flexible = |i: usize| i == 0 || flex_weight(&cache.titles[i], cache.widths[i]).is_some();
                    // A column the user has dragged holds a width of its own. Name, and any
                    // flexible column the user has not sized, share what the others leave.
                    let set = |i: usize| user.contains_key(&cache.titles[i]);
                    let free = |i: usize| flexible(i) && !set(i);
                    let least = |i: usize| col_least(i, cache, &header_mins);
                    let fixed_width = |i: usize| {
                        user.get(&cache.titles[i])
                            .copied()
                            .unwrap_or(cache.widths[i])
                            .max(least(i))
                    };
                    let weight = |i: usize| {
                        if i == 0 {
                            3.0
                        } else {
                            flex_weight(&cache.titles[i], cache.widths[i]).unwrap_or(1.0)
                        }
                    };
                    let min_of = |i: usize| {
                        if i == 0 {
                            NAME_MIN
                        } else {
                            flex_min(&cache.titles[i], cache.widths[i])
                        }
                    };
                    // A point narrower than the scroll area, or the table fills it exactly and the
                    // rounding of the area's edge to whole pixels makes a scroll bar appear.
                    ui.set_max_width(ui.available_width() - 1.0);
                    // The room the columns share, once the check box, the actions column and the
                    // gaps around them have had theirs.
                    let card = ui.available_width() - CHECK_WIDTH - MORE_WIDTH - 2.0 * space::S;
                    // The table is laid out from the left, leftmost column first. Name, then
                    // Namespace, then the long free-text columns claim what is left once the other
                    // columns have reserved their least readable widths, each in proportion to its
                    // weight; the columns at their defaults give up exactly as much of their slack
                    // above that least width as was claimed, so none is squeezed further than it
                    // must be and the table still ends flush with the card's right edge. Only when
                    // even the least widths cannot fit does the table overflow into the card's
                    // scroll bar.
                    let loose: Vec<usize> = visible.iter().copied().filter(|&i| !free(i) && !set(i)).collect();
                    let free_cols: Vec<usize> = visible.iter().copied().filter(|&i| free(i)).collect();
                    let set_sum: f32 = visible
                        .iter()
                        .filter(|&&i| set(i))
                        .map(|&i| fixed_width(i) + space::S)
                        .sum();
                    let default_sum: f32 = loose.iter().map(|&i| cache.widths[i] + space::S).sum();
                    let loose_least: f32 = loose.iter().map(|&i| least(i) + space::S).sum();
                    let reserve = default_sum.max(loose_least);
                    let free_room = (card - set_sum - reserve - free_cols.len() as f32 * space::S).max(0.0);
                    // Shared out by weight, but a column never takes less than its minimum: what
                    // one leaves on the table is shared among the rest again.
                    let mut widths_of_free: BTreeMap<usize, f32> = BTreeMap::new();
                    let mut pool = free_room;
                    let mut waiting: Vec<usize> = free_cols.clone();
                    while !waiting.is_empty() {
                        let weight_left: f32 = waiting.iter().map(|&i| weight(i)).sum();
                        let under: Vec<usize> = waiting
                            .iter()
                            .copied()
                            .filter(|&i| pool * weight(i) / weight_left < min_of(i))
                            .collect();
                        if under.is_empty() {
                            for &i in &waiting {
                                widths_of_free.insert(i, (pool * weight(i) / weight_left).floor());
                            }
                            break;
                        }
                        for i in under {
                            widths_of_free.insert(i, min_of(i).floor());
                            pool -= min_of(i);
                        }
                        pool = pool.max(0.0);
                        waiting.retain(|&i| !widths_of_free.contains_key(&i));
                    }
                    let free_used: f32 = free_cols.iter().map(|&i| widths_of_free[&i] + space::S).sum();
                    let leftover = card - set_sum - free_used;
                    let slack = (default_sum - loose_least).max(0.0);
                    let cut = (default_sum - leftover).max(0.0).min(slack);
                    let give = |i: usize| {
                        if slack > 0.0 {
                            (cache.widths[i] - least(i)) * (cut / slack)
                        } else {
                            0.0
                        }
                    };
                    // Every column's width this frame, in the order shown. The handles between
                    // columns start their drags from these.
                    col_widths = visible
                        .iter()
                        .map(|&i| {
                            let width = if free(i) {
                                widths_of_free[&i]
                            } else if set(i) {
                                fixed_width(i)
                            } else {
                                (cache.widths[i] - give(i)).floor()
                            };
                            (i, width)
                        })
                        .collect();
                    let width_for = |i: usize| col_widths.iter().find(|c| c.0 == i).map_or(0.0, |c| c.1);
                    let mut table = TableBuilder::new(ui)
                        .id_salt((key, visible.len()))
                        .striped(false)
                        // The columns are sized above and resized by the handles drawn after the
                        // table: egui_extras' own handle moves a column's edge without the neighbour
                        // giving way, so the edge ran away from the pointer.
                        .resizable(false)
                        .auto_shrink([false, false])
                        .sense(egui::Sense::click())
                        .cell_layout(Layout::left_to_right(Align::Center))
                        .column(Column::exact(CHECK_WIDTH));
                    for &i in &visible {
                        table = table.column(Column::exact(width_for(i)).clip(true));
                    }
                    table = table.column(Column::remainder().at_least(MORE_WIDTH));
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
                                header.col(|ui| {
                                    edges.retain(|e| e.0 != i);
                                    edges.push((i, ui.max_rect().right() + ui.spacing().item_spacing.x / 2.0));
                                    let sorted = sort.0 == i;
                                    let arrow = match (sorted, sort.1) {
                                        (false, _) => "",
                                        (true, _) => "      ",
                                    };
                                    let text = RichText::new(format!("{}{arrow}", cache.headers[i]))
                                        .semibold()
                                        .size(super::text::XS)
                                        .extra_letter_spacing(super::text::CAPTION_SPACING)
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
                                row.col(|ui| {
                                    let mut on = list.checked.contains(&id);
                                    if super::checkbox_centered(ui, &mut on, p).changed() {
                                        toggled.push((id.clone(), on));
                                    }
                                });
                                for &i in &visible {
                                    let cell = &r.cells[i];
                                    let title = cache.titles[i].as_str();
                                    row.col(|ui| {
                                        cell_contents(ui, cell, title, i == 0, cache.numeric[i], p);
                                    });
                                }
                                row.col(|ui| {
                                    let more = super::more_button_centered(ui, p);
                                    egui::Popup::menu(&more).show(|ui| object_menu(ui, conn, key, &r.obj, actions));
                                });
                                let response = row.response();
                                // The row's band, from hairline to hairline.
                                let band = response.rect.expand2(egui::vec2(0.0, row_gap / 2.0));
                                if index != last {
                                    separators.push(band.bottom());
                                }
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
            // The border between two neighbouring columns: drag it to move it, double-click to give
            // both columns their default widths back. While it is held down it carries every column
            // to its right bodily — the column left of it takes the width — so the border stays
            // under the pointer and the table grows or shrinks, scrolling when it no longer fits
            // the card. Let go, and only the column the border moves keeps its new width; the rest
            // stretch and give way until the table spans the card again.
            let mut changed = false;
            if reset_widths {
                changed = !user.is_empty();
                user.clear();
            }
            let handle_clip = egui::Rect::from_x_y_ranges(band.x_range(), band.top()..=body.bottom());
            let handle_painter = ui.painter().with_clip_rect(handle_clip);
            for k in 0..edges.len().saturating_sub(1) {
                let ((a, x), (b, _)) = (edges[k], edges[k + 1]);
                // Scrolled out of the card.
                if x <= band.left() + 1.0 || x >= band.right() - 1.0 {
                    continue;
                }
                let x = ui.painter().round_to_pixel_center(x);
                // Only the header grabs: a press in a row is a click on the row, however close it is
                // to a border.
                let grab = egui::Rect::from_x_y_ranges((x - HANDLE_GRAB)..=(x + HANDLE_GRAB), band.y_range());
                let id = ui.id().with(("column-handle", key, a));
                let response = ui.interact(grab, id, egui::Sense::click_and_drag());
                let pointer_x = ui.input(|i| i.pointer.interact_pos().map(|p| p.x));
                let drag_id = id.with("drag");
                let width_of = |i: usize| col_widths.iter().find(|c| c.0 == i).map_or(0.0, |c| c.1);
                // The drag counts from where the button went down: egui reports it started only
                // after the pointer has moved a few points.
                if response.drag_started()
                    && let Some(pointer) = ui.input(|i| i.pointer.press_origin().map(|p| p.x))
                {
                    // While the border is held down every column keeps the width it had when the
                    // drag began: the border carries the columns to its right bodily, instead of
                    // handing width from one neighbour to the other, and the table grows or
                    // shrinks with the drag, scrolling when it no longer fits the card. The widths
                    // the user had set before the drag go with it, because only the column the
                    // border moves keeps a width of its own once the drag ends — the rest go back
                    // to stretching and giving way, so a drag never pins the whole table down.
                    let before = user.clone();
                    for &(i, w) in &col_widths {
                        user.insert(cache.titles[i].clone(), w.round());
                    }
                    let start = ColumnDrag {
                        pointer,
                        left: width_of(a),
                        before,
                    };
                    ui.data_mut(|d| d.insert_temp(drag_id, start));
                }
                if response.dragged()
                    && let (Some(pointer), Some(start)) = (pointer_x, ui.data(|d| d.get_temp::<ColumnDrag>(drag_id)))
                {
                    drag_columns(&mut user, cache, &header_mins, a, &start, pointer - start.pointer);
                    changed = true;
                }
                if response.drag_stopped()
                    && let Some(start) = ui.data(|d| d.get_temp::<ColumnDrag>(drag_id))
                {
                    let dropped = user.get(&cache.titles[a]).copied().unwrap_or(start.left);
                    user = start.before;
                    // A border that never moved leaves no width behind.
                    if (dropped - start.left).abs() > 0.5 {
                        user.insert(cache.titles[a].clone(), dropped);
                    }
                    changed = true;
                    ui.data_mut(|d| d.remove::<ColumnDrag>(drag_id));
                }
                if response.double_clicked() {
                    changed |= user.remove(&cache.titles[a]).is_some();
                    changed |= user.remove(&cache.titles[b]).is_some();
                }
                let active = response.dragged();
                let hot = !active && response.hovered() && !ui.input(|i| i.pointer.any_down());
                if active || hot {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeColumn);
                    // Hovered, the border is lit in the header; while it is dragged it runs the whole
                    // height of the table, to line the rows up by.
                    let color = if active { p.accent } else { p.accent.gamma_multiply(0.6) };
                    let bottom = if active { body.bottom() } else { band.bottom() };
                    let bar = egui::Rect::from_x_y_ranges((x - 1.0)..=(x + 1.0), band.top()..=bottom);
                    handle_painter.rect_filled(bar, 1.0, color);
                } else {
                    // At rest only a short tick in the header marks the border.
                    let (mid, half) = (band.center().y, size::TABLE_HEADER * 0.28);
                    handle_painter.vline(
                        x,
                        (mid - half)..=(mid + half),
                        Stroke::new(1.0, p.muted.gamma_multiply(0.35)),
                    );
                }
            }
            if changed {
                ui.data_mut(|d| d.insert_persisted(widths_id, user.clone()));
            }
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
            // Snapped to whole pixels so every line is one crisp pixel row at any interface size.
            let lines: Vec<egui::Shape> = separators
                .iter()
                .map(|&y| {
                    let y = painter.round_to_pixel_center(y);
                    egui::Shape::hline(body.x_range(), y, hairline)
                })
                .collect();
            painter.set(lines_shape, egui::Shape::Vec(lines));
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

/// Narrowest a column that is not flexible can be dragged to, whatever its title.
const MIN_COLUMN: f32 = 40.0;
/// How far either side of a column border the pointer grabs its handle.
const HANDLE_GRAB: f32 = 5.0;

/// Where a drag of a column border started: the pointer, the width of the column left of the
/// border, and the widths the user had set before it began.
#[derive(Clone)]
struct ColumnDrag {
    pointer: f32,
    left: f32,
    before: BTreeMap<String, f32>,
}

/// The width a column's header needs to show whole. `header` is the title, upper-cased.
fn header_min(ui: &egui::Ui, header: &str) -> f32 {
    let galley = ui.painter().layout_no_wrap(
        header.to_owned(),
        egui::FontId::new(super::text::XS, crate::theme::semibold()),
        egui::Color32::WHITE,
    );
    (galley.size().x + super::text::CAPTION_SPACING * header.chars().count() as f32 + 2.0 * space::M).max(MIN_COLUMN)
}

/// The narrowest the user can drag column `i` to: its title stays readable, but a column that is
/// narrower than that by default can still be returned to its default.
fn col_least(i: usize, cache: &RowCache, header_mins: &[f32]) -> f32 {
    if i == 0 {
        NAME_MIN
    } else if flex_weight(&cache.titles[i], cache.widths[i]).is_some() {
        flex_min(&cache.titles[i], cache.widths[i])
    } else {
        header_mins[i].min(cache.widths[i]).max(MIN_COLUMN)
    }
}

/// Moves the border left of column `a`'s right neighbour by `dx` from where the drag started: `a`
/// takes the width, and every column to its right keeps its own, so they all shift with the border
/// and the table's width changes with the drag. The columns were all fixed when the drag began, so
/// nothing is resized behind the user's back; `a` only stops at its least readable width.
fn drag_columns(
    user: &mut BTreeMap<String, f32>,
    cache: &RowCache,
    header_mins: &[f32],
    a: usize,
    start: &ColumnDrag,
    dx: f32,
) {
    let left = (start.left + dx).max(col_least(a, cache, header_mins)).round();
    user.insert(cache.titles[a].clone(), left);
}

const CHECK_WIDTH: f32 = 32.0;
/// Wide enough to keep the actions button clear of the floating scroll bar.
const MORE_WIDTH: f32 = 44.0;
const NAME_MIN: f32 = 180.0;

/// Columns at least this wide by default (long free text such as event messages) share the
/// leftover width with Name instead of having a fixed width.
const FLEX_FROM: f32 = 300.0;
const FLEX_MIN: f32 = 200.0;

/// The minimum width of a flexible column, or `None` for a fixed one.
fn flex_width(default: f32) -> Option<f32> {
    (default >= FLEX_FROM).then_some(FLEX_MIN)
}

/// How much of the spare width a data column takes relative to the others, or `None` when it keeps
/// a fixed width. Namespace grows with Name so long namespaces are not cut off.
fn flex_weight(title: &str, default: f32) -> Option<f32> {
    if title == "Namespace" {
        Some(2.0)
    } else {
        flex_width(default).map(|_| 3.0)
    }
}

/// The least width a flexible column is given.
fn flex_min(title: &str, default: f32) -> f32 {
    if title == "Namespace" {
        // Namespaces cut off with an ellipsis; they may give up some of their default width first.
        default.min(100.0)
    } else {
        flex_width(default).unwrap_or(default)
    }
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
    if !cell.marks.is_empty() {
        containers_boxes(ui, cell, p);
        return;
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
        text = text.size(super::text::M).strong().medium();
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

/// A pod's containers as a row of small boxes, one each, coloured by state: green ready, amber
/// starting or not ready, red failing, grey finished. Hovering lists them by name.
fn containers_boxes(ui: &mut egui::Ui, cell: &Cell, p: &Palette) {
    const BOX: f32 = 10.0;
    let n = cell.marks.len() as f32;
    let width = n * BOX + (n - 1.0) * space::XS;
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        // Keep right-aligned content off the next column's left-aligned text.
        ui.add_space(space::M);
        let (rect, response) = ui.allocate_exact_size(egui::vec2(width, BOX), egui::Sense::hover());
        for (i, mark) in cell.marks.iter().enumerate() {
            let color = match mark.health {
                Health::Neutral => p.muted.gamma_multiply(0.45),
                health => p.health(health),
            };
            let min = rect.min + egui::vec2(i as f32 * (BOX + space::XS), 0.0);
            ui.painter()
                .rect_filled(egui::Rect::from_min_size(min, egui::vec2(BOX, BOX)), 2.0, color);
        }
        // The tooltip is built only while hovered: the rows off the pointer format nothing.
        if response.hovered() {
            let list: Vec<String> = cell.marks.iter().map(|m| format!("{}: {}", m.name, m.state)).collect();
            response.on_hover_text(format!("{} ready\n{}", cell.text, list.join("\n")));
        }
    });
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

/// One thing that can be done to an object. The list rows' menu and the details drawer's buttons are
/// both drawn from the same [`object_actions`], so they can never disagree.
pub struct ObjAction {
    /// Stable name, for callers that handle an action themselves.
    pub id: &'static str,
    pub label: String,
    pub icon: super::Icon,
    pub kind: ObjActionKind,
    pub danger: bool,
}

pub enum ObjActionKind {
    /// Does it on a click.
    Run(Action),
    /// Asks which one first: a container, a port.
    Pick(Vec<PickItem>),
}

/// One choice in a [`ObjActionKind::Pick`] menu.
pub struct PickItem {
    pub label: String,
    /// A status dot before the label: lit for a running container, dim for one that is not.
    pub running: Option<bool>,
    pub action: Action,
}

impl PickItem {
    fn new(label: impl Into<String>, action: Action) -> Self {
        Self {
            label: label.into(),
            running: None,
            action,
        }
    }
}

impl ObjAction {
    fn run(id: &'static str, label: &str, icon: super::Icon, action: Action) -> Self {
        Self {
            id,
            label: label.into(),
            icon,
            kind: ObjActionKind::Run(action),
            danger: false,
        }
    }

    fn pick(id: &'static str, label: &str, icon: super::Icon, items: Vec<PickItem>) -> Self {
        Self {
            id,
            label: label.into(),
            icon,
            kind: ObjActionKind::Pick(items),
            danger: false,
        }
    }

    /// Draws this action as a menu entry.
    pub fn show_in_menu(self, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
        let text = if self.danger {
            RichText::new(&self.label).color(egui::Color32::from_rgb(232, 84, 84))
        } else {
            RichText::new(&self.label)
        };
        match self.kind {
            ObjActionKind::Run(action) => {
                if ui.button(text).clicked() {
                    actions.push(action);
                    ui.close();
                }
            }
            ObjActionKind::Pick(items) => {
                ui.menu_button(text, |ui| {
                    for item in items {
                        if ui.button(item.label).clicked() {
                            actions.push(item.action);
                            ui.close();
                        }
                    }
                });
            }
        }
    }

    /// Draws this action as an icon button with its name as the tooltip. One that needs a choice
    /// opens a drop-down of the choices below it.
    pub fn show_as_icon(self, ui: &mut egui::Ui, p: &Palette, actions: &mut Vec<Action>) {
        match self.kind {
            ObjActionKind::Run(action) => {
                if super::icon_button_styled(ui, self.icon, &self.label, self.danger, false, p).clicked() {
                    actions.push(action);
                }
            }
            ObjActionKind::Pick(items) => {
                let response = super::icon_button_styled(ui, self.icon, &self.label, self.danger, true, p);
                egui::Popup::menu(&response).show(|ui| {
                    // Rows are drawn by hand so the text sits on the left, after the status dot.
                    let font = egui::TextStyle::Button.resolve(ui.style());
                    let galleys: Vec<_> = items
                        .iter()
                        .map(|item| ui.painter().layout_no_wrap(item.label.clone(), font.clone(), p.text))
                        .collect();
                    let widest = galleys.iter().map(|g| g.size().x).fold(0.0, f32::max);
                    let dots = items.iter().any(|item| item.running.is_some());
                    let dot_room = if dots { space::M + space::XS } else { 0.0 };
                    let width = (widest + dot_room + 2.0 * space::S).max(120.0);
                    for (item, galley) in items.into_iter().zip(galleys) {
                        let (rect, response) =
                            ui.allocate_exact_size(egui::vec2(width, size::CONTROL_S), egui::Sense::click());
                        response.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::WidgetType::Button, true, item.label.as_str())
                        });
                        if response.hovered() {
                            ui.painter().rect_filled(rect, radius::S, p.hover());
                        }
                        let mut x = rect.left() + space::S;
                        if let Some(running) = item.running {
                            let color = if running { p.ok } else { p.muted.gamma_multiply(0.5) };
                            ui.painter()
                                .circle_filled(egui::pos2(x + space::XS, rect.center().y), 3.5, color);
                            x += dot_room;
                        }
                        let top = rect.center().y - galley.size().y / 2.0;
                        ui.painter().galley(egui::pos2(x, top), galley, p.text);
                        if response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            actions.push(item.action);
                            ui.close();
                        }
                    }
                });
            }
        }
    }
}

/// Everything that can be done to this object, in display order, ending with Delete when allowed.
pub fn object_actions(conn: &Connection, key: &str, obj: &DynamicObject) -> Vec<ObjAction> {
    use super::Icon;
    let ns = util::namespace(obj).to_string();
    let name = util::name(obj).to_string();
    let obj_ref = ObjRef::new(key, &ns, &name);
    let info = conn.resource(key);
    let can = |verb: &str| info.as_ref().is_some_and(|i| i.can(verb));
    let mut out = Vec::new();

    // The assistant reads the same objects with its own tools, so it is offered for every kind and
    // needs no permission of its own. It leads the list: it is the diagnostic entry point, not an
    // edit, and it is the reason many users open this menu at all.
    out.push(ObjAction::run(
        "ask-ai",
        "Ask AI",
        Icon::Sparkle,
        Action::AskAiAbout(obj_ref.clone()),
    ));

    if key == "Pod" {
        let containers: Vec<String> = util::arr_at(obj, "/spec/containers")
            .iter()
            .map(|c| util::vstr(c, "/name").to_string())
            .collect();
        let mut all = containers.clone();
        all.extend(
            util::arr_at(obj, "/spec/initContainers")
                .iter()
                .map(|c| util::vstr(c, "/name").to_string()),
        );
        let running = running_containers(obj);
        let (shell_ns, shell_pod) = (ns.clone(), name.clone());
        out.push(per_container(
            "shell",
            "Shell",
            Icon::Terminal,
            &containers,
            &running,
            move |c| Action::OpenShell {
                namespace: shell_ns.clone(),
                pod: shell_pod.clone(),
                container: c,
            },
        ));
        let (logs_ns, logs_pod) = (ns.clone(), name.clone());
        out.push(per_container("logs", "Logs", Icon::Lines, &all, &running, move |c| {
            Action::OpenLogs {
                namespace: logs_ns.clone(),
                pod: logs_pod.clone(),
                container: c,
            }
        }));
        let ports: Vec<u16> = util::arr_at(obj, "/spec/containers")
            .iter()
            .flat_map(|c| {
                util::varr(c, "/ports")
                    .iter()
                    .filter_map(|p| util::vi64(p, "/containerPort"))
            })
            .filter_map(|p| u16::try_from(p).ok())
            .collect();
        if let Some(action) = forward_action(Target::Pod, &ns, &name, ports) {
            out.push(action);
        }
        out.push(ObjAction::run(
            "traffic",
            "Capture traffic",
            Icon::Pulse,
            Action::CaptureTraffic(Scope::Pod {
                namespace: ns.clone(),
                name: name.clone(),
            }),
        ));
    }
    if matches!(key, "Deployment.apps" | "StatefulSet.apps" | "DaemonSet.apps") {
        out.push(ObjAction::run(
            "traffic",
            "Capture traffic",
            Icon::Pulse,
            Action::CaptureTraffic(Scope::Workload {
                namespace: ns.clone(),
                name: name.clone(),
            }),
        ));
    }
    if key == "Service" {
        let ports: Vec<u16> = util::arr_at(obj, "/spec/ports")
            .iter()
            .filter_map(|p| util::vi64(p, "/port"))
            .filter_map(|p| u16::try_from(p).ok())
            .collect();
        if let Some(action) = forward_action(Target::Service, &ns, &name, ports) {
            out.push(action);
        }
    }
    if kinds::is_scalable(key) && can("patch") {
        let replicas = util::i64_at(obj, "/spec/replicas").unwrap_or(1);
        out.push(ObjAction::run(
            "scale",
            "Scale",
            Icon::Scale,
            Action::ScaleDialog(vec![obj_ref.clone()], replicas),
        ));
    }
    if kinds::is_restartable(key) && can("patch") {
        out.push(ObjAction::run(
            "restart",
            "Restart",
            Icon::Reload,
            Action::Confirm {
                title: "Restart workload?".into(),
                message: format!(
                    "Roll out new pods for {}. Existing pods are replaced gradually.",
                    obj_ref.label()
                ),
                op: Op::Restart(obj_ref.clone()),
            },
        ));
    }
    if key == "CronJob.batch" && can("patch") {
        // Running a job now (a backup, a migration) is not undone by anything, and the button sits
        // among the other icons in the drawer: it asks first.
        out.push(ObjAction::run(
            "trigger",
            "Trigger",
            Icon::Play,
            Action::Confirm {
                title: "Run this CronJob now?".into(),
                message: format!(
                    "A Job is created from the template of {} and starts right away.",
                    obj_ref.label()
                ),
                op: Op::TriggerCronJob(obj_ref.clone()),
            },
        ));
        let suspended = util::get(obj, "/spec/suspend")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        out.push(ObjAction::run(
            "suspend",
            if suspended { "Resume" } else { "Suspend" },
            if suspended { Icon::Play } else { Icon::Pause },
            Action::Run(Op::Suspend(obj_ref.clone(), !suspended)),
        ));
    }
    if key == "Node" && can("patch") {
        let cordoned = util::get(obj, "/spec/unschedulable")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        out.push(if cordoned {
            ObjAction::run(
                "cordon",
                "Uncordon",
                Icon::Play,
                Action::Run(Op::Uncordon(name.clone())),
            )
        } else {
            ObjAction::run("cordon", "Cordon", Icon::Ban, Action::Run(Op::Cordon(name.clone())))
        });
        out.push(ObjAction::run(
            "drain",
            "Drain",
            Icon::Drain,
            Action::Confirm {
                title: format!("Drain node {name}?"),
                message: "The node is cordoned and its pods are evicted, except DaemonSet and mirror pods.".into(),
                op: Op::Drain(name.clone()),
            },
        ));
    }
    out.push(ObjAction::run(
        "edit-yaml",
        "Edit YAML",
        Icon::Edit,
        Action::Edit(obj_ref.clone()),
    ));
    if can("delete") {
        let mut delete = ObjAction::run(
            "delete",
            "Delete",
            Icon::Trash,
            Action::Confirm {
                title: format!("Delete {}?", obj_ref.key.split('.').next().unwrap_or("object")),
                message: format!("{} will be deleted. This cannot be undone.", obj_ref.label()),
                op: Op::Delete(vec![obj_ref.clone()]),
            },
        );
        delete.danger = true;
        out.push(delete);
    }
    out
}

/// The per-object action menu of a list row: every action of [`object_actions`], Delete set apart.
pub fn object_menu(ui: &mut egui::Ui, conn: &Connection, key: &str, obj: &DynamicObject, actions: &mut Vec<Action>) {
    for action in object_actions(conn, key, obj) {
        if action.danger {
            ui.separator();
        }
        action.show_in_menu(ui, actions);
    }
}

/// "Forward port": a choice of the given ports, or nothing to offer without any.
fn forward_action(target: Target, namespace: &str, name: &str, ports: Vec<u16>) -> Option<ObjAction> {
    if ports.is_empty() {
        return None;
    }
    let items = ports
        .into_iter()
        .map(|port| {
            PickItem::new(
                port.to_string(),
                Action::ForwardDialog {
                    target,
                    namespace: namespace.to_string(),
                    name: name.to_string(),
                    port,
                },
            )
        })
        .collect();
    Some(ObjAction::pick("forward", "Forward port", super::Icon::Network, items))
}

/// An action on a pod's container: direct for one container, a choice for several, each marked
/// with whether it is running.
fn per_container(
    id: &'static str,
    label: &str,
    icon: super::Icon,
    containers: &[String],
    running: &[String],
    make: impl Fn(Option<String>) -> Action,
) -> ObjAction {
    if containers.len() <= 1 {
        return ObjAction::run(id, label, icon, make(containers.first().cloned()));
    }
    let items = containers
        .iter()
        .map(|c| PickItem {
            label: c.clone(),
            running: Some(running.contains(c)),
            action: make(Some(c.clone())),
        })
        .collect();
    ObjAction::pick(id, label, icon, items)
}

/// Names of a pod's containers, init containers included, that are running now.
fn running_containers(obj: &DynamicObject) -> Vec<String> {
    ["/status/containerStatuses", "/status/initContainerStatuses"]
        .iter()
        .flat_map(|path| util::arr_at(obj, path))
        .filter(|c| c.pointer("/state/running").is_some())
        .map(|c| util::vstr(c, "/name").to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn denied_list_and_watch_explain_access_without_claiming_empty() {
        let denied = |operation, unauthorized| StoreState::AccessDenied {
            operation,
            unauthorized,
            detail: String::new(),
        };
        let (title, message) = access_message(&denied("list", false), "Secret", true, false).unwrap();
        assert_eq!(title, "Access denied");
        assert!(message.contains("permission to list Secret cluster-wide"));
        assert!(message.contains("Access within individual namespaces may differ"));
        assert!(!message.contains("stale"));
        assert!(!message.contains("No items"));
        assert!(!message.contains("retrying"));

        let (_, message) = access_message(&denied("watch", false), "Secret", true, true).unwrap();
        assert!(message.contains("permission to watch Secret"));
        assert!(message.contains("stale"));
        let (title, message) = access_message(&denied("list", true), "Node", false, false).unwrap();
        assert_eq!(title, "Authentication required");
        assert!(!message.contains("all namespaces"));
        assert!(access_message(&StoreState::Error("temporary".into()), "Secret", true, false).is_none());
        assert!(access_message(&StoreState::Ready, "Secret", true, false).is_none());
    }
}
