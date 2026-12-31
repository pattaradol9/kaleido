//! Cluster overview, workloads overview and the port forwarding page.

use super::{radius, size, space};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use eframe::egui::{self, RichText};
use kube::api::DynamicObject;

use super::card;
use crate::app::{Action, ClusterView, ObjRef};
use crate::k8s::columns;
use crate::k8s::conn::Connection;
use crate::k8s::kinds::Page;
use crate::k8s::portforward::{Forward, ForwardState, Target};
use crate::k8s::store::StoreVersion;
use crate::k8s::util::{self, Health};
use crate::theme::Palette;
use crate::theme::Weight as _;

fn in_namespaces(view: &ClusterView, obj: &DynamicObject) -> bool {
    view.namespaces.is_empty() || view.namespaces.contains(util::namespace(obj))
}

/// What a resource kind uses, asks for and may use at most, against what the nodes can give.
struct Resource {
    title: &'static str,
    /// "11.58 cores allocatable"
    subtitle: String,
    capacity: f64,
    used: Option<f64>,
    requests: f64,
    limits: f64,
    /// Total usage over time, in the same unit as `capacity`.
    history: Vec<f64>,
    format: fn(f64) -> String,
}

/// CPU as "4.65 cores", or millicores when under one core.
fn cores(millis: f64) -> String {
    if millis >= 1000.0 {
        format!("{} cores", util::fmt_cpu(millis))
    } else {
        util::fmt_cpu(millis)
    }
}

/// One node's usage against what it can allocate.
struct NodeUsage {
    name: String,
    cpu: Option<f32>,
    memory: Option<f32>,
}

/// A title, how to read a pod's figure and how to write it, for one list of the busiest pods.
type RankedList = (&'static str, fn(&PodUsage) -> f64, fn(f64) -> String);

/// A pod's usage, from metrics-server.
#[derive(Clone)]
struct PodUsage {
    namespace: String,
    name: String,
    cpu: f64,
    memory: f64,
}

/// A warning shown in the overview's table.
struct WarningRow {
    object: String,
    message: String,
    age: String,
    target: ObjRef,
}

/// Everything the cluster overview shows, worked out from the live stores. It is rebuilt only when
/// one of them changes (see [`Key`]), not on every frame, which matters on a cluster with
/// thousands of pods.
pub struct Summary {
    key: Key,
    nodes: usize,
    /// For each node: whether it is ready, and its name with its status for a tooltip.
    node_squares: Vec<(bool, String)>,
    pods: usize,
    running: usize,
    pending: usize,
    failed: usize,
    done: usize,
    namespaces: usize,
    warning_events: usize,
    have_usage: bool,
    cpu: Resource,
    memory: Resource,
    node_usage: Vec<NodeUsage>,
    top_cpu: Vec<PodUsage>,
    top_memory: Vec<PodUsage>,
    warnings: Vec<WarningRow>,
}

/// What a [`Summary`] was built from: when any of it differs, the summary is stale.
#[derive(PartialEq, Eq)]
struct Key {
    stores: [Option<StoreVersion>; 4],
    metrics: u64,
    namespaces: BTreeSet<String>,
    /// The half minute, so the ages in the warnings keep counting on a cluster where nothing
    /// changes and no metrics arrive.
    tick: i64,
}

fn revision(conn: &Connection, kind: &str) -> Option<StoreVersion> {
    conn.store(kind).map(|s| s.version())
}

fn summary_key(conn: &Connection, view: &ClusterView) -> Key {
    Key {
        stores: ["Node", "Pod", "Event", "Namespace"].map(|kind| revision(conn, kind)),
        metrics: conn.metrics.read().unwrap().revision,
        namespaces: view.namespaces.clone(),
        tick: util::now().as_second() / 30,
    }
}

/// How many busiest pods are listed for each of CPU and memory.
const BUSIEST_SHOWN: usize = 5;

fn summarize(conn: &Connection, view: &ClusterView, key: Key) -> Summary {
    let nodes = conn.store("Node").map(|s| s.list()).unwrap_or_default();
    let pods = conn.store("Pod").map(|s| s.list()).unwrap_or_default();

    fn alloc<'a>(n: &'a DynamicObject, resource: &str) -> &'a str {
        util::str_at(n, &format!("/status/allocatable/{resource}"))
    }
    let (mut cap_cpu, mut cap_mem) = (0.0, 0.0);
    for n in &nodes {
        cap_cpu += util::cpu_millis(alloc(n, "cpu"));
        cap_mem += util::bytes(alloc(n, "memory"));
    }
    let (mut req_cpu, mut req_mem, mut lim_cpu, mut lim_mem) = (0.0, 0.0, 0.0, 0.0);
    for pod in pods
        .iter()
        .filter(|p| !matches!(util::str_at(p, "/status/phase"), "Succeeded" | "Failed"))
    {
        req_cpu += util::pod_resource(pod, "requests", "cpu");
        req_mem += util::pod_resource(pod, "requests", "memory");
        lim_cpu += util::pod_resource(pod, "limits", "cpu");
        lim_mem += util::pod_resource(pod, "limits", "memory");
    }

    let metrics = conn.metrics.read().unwrap();
    let used_cpu: f64 = metrics.nodes.values().map(|u| u.cpu).sum();
    let used_mem: f64 = metrics.nodes.values().map(|u| u.memory).sum();
    let have_usage = !metrics.nodes.is_empty();
    let history_cpu: Vec<f64> = metrics.history.iter().map(|u| u.cpu).collect();
    let history_mem: Vec<f64> = metrics.history.iter().map(|u| u.memory).collect();
    let mut node_usage: Vec<NodeUsage> = nodes
        .iter()
        .map(|n| {
            let usage = metrics.nodes.get(util::name(n));
            let share = |used: f64, cap: f64| (cap > 0.0).then_some((used / cap) as f32);
            NodeUsage {
                name: util::name(n).to_string(),
                cpu: usage.and_then(|u| share(u.cpu, util::cpu_millis(alloc(n, "cpu")))),
                memory: usage.and_then(|u| share(u.memory, util::bytes(alloc(n, "memory")))),
            }
        })
        .collect();
    let mut pod_usage: Vec<PodUsage> = metrics
        .pods
        .iter()
        .filter(|((ns, _), _)| view.namespaces.is_empty() || view.namespaces.contains(ns))
        .map(|((ns, name), u)| PodUsage {
            namespace: ns.clone(),
            name: name.clone(),
            cpu: u.cpu,
            memory: u.memory,
        })
        .collect();
    drop(metrics);
    let busiest = |n: &NodeUsage| n.cpu.unwrap_or(-1.0).max(n.memory.unwrap_or(-1.0));
    node_usage.sort_by(|a, b| busiest(b).total_cmp(&busiest(a)).then_with(|| a.name.cmp(&b.name)));
    let top = |pods: &mut Vec<PodUsage>, value: fn(&PodUsage) -> f64| -> Vec<PodUsage> {
        pods.sort_by(|a, b| value(b).total_cmp(&value(a)).then_with(|| a.name.cmp(&b.name)));
        pods.iter().take(BUSIEST_SHOWN).cloned().collect()
    };
    let top_cpu = top(&mut pod_usage, |u| u.cpu);
    let top_memory = top(&mut pod_usage, |u| u.memory);

    let phase = |phase: &str| {
        pods.iter()
            .filter(|p| util::str_at(p, "/status/phase") == phase)
            .count()
    };
    let warning_events = conn
        .store("Event")
        .map(|s| {
            s.list()
                .iter()
                .filter(|e| util::str_at(e, "/type") == "Warning")
                .count()
        })
        .unwrap_or(0);

    Summary {
        nodes: nodes.len(),
        node_squares: nodes
            .iter()
            .map(|n| {
                let status = columns::node_status(n);
                (status.starts_with("Ready"), format!("{}  ·  {status}", util::name(n)))
            })
            .collect(),
        pods: pods.len(),
        running: phase("Running"),
        pending: phase("Pending"),
        failed: phase("Failed"),
        done: phase("Succeeded"),
        namespaces: conn.namespaces().len(),
        warning_events,
        have_usage,
        cpu: Resource {
            title: "CPU",
            subtitle: format!("{} cores allocatable", util::fmt_cpu(cap_cpu)),
            capacity: cap_cpu,
            used: have_usage.then_some(used_cpu),
            requests: req_cpu,
            limits: lim_cpu,
            history: history_cpu,
            format: cores,
        },
        memory: Resource {
            title: "Memory",
            subtitle: format!("{} allocatable", util::fmt_bytes(cap_mem)),
            capacity: cap_mem,
            used: have_usage.then_some(used_mem),
            requests: req_mem,
            limits: lim_mem,
            history: history_mem,
            format: util::fmt_bytes,
        },
        node_usage,
        top_cpu,
        top_memory,
        warnings: warning_rows(view, conn, &nodes),
        key,
    }
}

pub fn cluster(
    ui: &mut egui::Ui,
    view: &mut ClusterView,
    conn: &Arc<Connection>,
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    let key = summary_key(conn, view);
    if view.overview.as_ref().is_none_or(|s| s.key != key) {
        view.overview = Some(summarize(conn, view, key));
    }
    let Some(s) = view.overview.as_ref() else { return };

    super::scroll_to_edge(ui, space::XL, |ui| {
        super::card_columns(ui, 4, |cols| {
            let ok_or = |good: bool| if good { p.ok } else { p.warning };
            let ready = s.node_squares.iter().filter(|(ready, _)| *ready).count();
            stat(
                &mut cols[0],
                "Nodes",
                &format!("{ready}/{}", s.nodes),
                "ready",
                ok_or(ready == s.nodes),
                p,
                |ui| {
                    let squares: Vec<(egui::Color32, String)> = s
                        .node_squares
                        .iter()
                        .map(|(ready, tip)| (if *ready { p.ok } else { p.error }, tip.clone()))
                        .collect();
                    super::charts::squares(ui, &squares);
                },
            );
            stat(
                &mut cols[1],
                "Pods",
                &s.running.to_string(),
                &format!("running of {} total", s.pods),
                p.accent,
                p,
                |ui| {
                    let other = s.pods.saturating_sub(s.running + s.pending + s.failed + s.done);
                    let parts = [
                        (s.running, p.ok),
                        (s.pending, p.pending),
                        (s.failed, p.error),
                        (s.done, p.muted),
                        (other, p.warning),
                    ];
                    let tip = format!(
                        "{} running · {} pending · {} failed · {} completed",
                        s.running, s.pending, s.failed, s.done
                    );
                    super::charts::segments(ui, &parts, tip, p);
                },
            );
            stat(
                &mut cols[2],
                "Namespaces",
                &s.namespaces.to_string(),
                "in the cluster",
                p.accent,
                p,
                |_| {},
            );
            stat(
                &mut cols[3],
                "Warnings",
                &s.warning_events.to_string(),
                "warning events",
                ok_or(s.warning_events == 0),
                p,
                |_| {},
            );
        });
        super::card_gap(ui);
        super::card_columns(ui, 2, |cols| {
            resource_card(&mut cols[0], &s.cpu, p);
            resource_card(&mut cols[1], &s.memory, p);
        });
        if s.have_usage {
            super::card_gap(ui);
            node_card(ui, &s.node_usage, p, actions);
            super::card_gap(ui);
            busiest_pods_card(ui, &s.top_cpu, &s.top_memory, p, actions);
        }
        super::card_gap(ui);
        warnings(ui, &s.warnings, p, actions);
    });
}

/// A stat tile: a status dot with a small caption, a big value, a note, and `extra` underneath.
/// The dot carries the colour, so the tile itself stays as calm as the other cards.
#[allow(clippy::too_many_arguments)]
pub(super) fn stat(
    ui: &mut egui::Ui,
    label: &str,
    value: &str,
    caption: &str,
    color: egui::Color32,
    p: &Palette,
    extra: impl FnOnce(&mut egui::Ui),
) {
    card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        ui.set_min_height(STAT_HEIGHT);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = space::S;
            let (dot, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
            ui.painter()
                .circle_filled(dot.center(), 6.0, color.gamma_multiply(0.22));
            ui.painter().circle_filled(dot.center(), 3.5, color);
            ui.label(
                RichText::new(label.to_uppercase())
                    .size(super::text::XS)
                    .semibold()
                    .extra_letter_spacing(super::text::CAPTION_SPACING)
                    .color(p.muted),
            );
        });
        ui.add_space(space::XS);
        ui.label(RichText::new(value).size(super::text::DISPLAY).semibold().color(p.text));
        ui.label(RichText::new(caption).size(super::text::S).color(p.muted));
        ui.add_space(space::S);
        extra(ui);
    });
}

/// Height every stat tile has at least, so a row of them lines up.
const STAT_HEIGHT: f32 = 112.0;

/// Colour for a share of capacity that is being used: calm until it gets tight.
fn pressure(fraction: f32, calm: egui::Color32, p: &Palette) -> egui::Color32 {
    if fraction > 0.9 {
        p.error
    } else if fraction > 0.75 {
        p.warning
    } else {
        calm
    }
}

/// One resource: the share in use now, its course over the last half hour, and how it compares with
/// what pods have asked for and may take.
fn resource_card(ui: &mut egui::Ui, r: &Resource, p: &Palette) {
    use super::charts::{Meter, area, meter};
    let share = |v: f64| if r.capacity > 0.0 { (v / r.capacity) as f32 } else { 0.0 };
    card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(RichText::new(r.title).size(super::text::L).semibold());
            ui.label(RichText::new(&r.subtitle).color(p.muted));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| match r.used {
                Some(used) => {
                    ui.label(RichText::new((r.format)(used)).color(p.muted));
                    ui.label(
                        RichText::new(format!("{:.0}%", share(used) * 100.0))
                            .size(super::text::DISPLAY)
                            .semibold(),
                    );
                }
                None => {
                    ui.label(RichText::new("no metrics-server").color(p.muted));
                }
            });
        });
        ui.add_space(space::M);

        let usage_color = pressure(r.used.map_or(0.0, share), p.accent, p);
        if r.used.is_some() {
            let samples: Vec<f32> = r.history.iter().map(|&v| share(v)).collect();
            let level = Some((share(r.requests), "requests"));
            let step = crate::k8s::conn::METRICS_INTERVAL.as_secs();
            area(ui, &samples, step, level, usage_color, 112.0, p);
        } else {
            ui.add_space(space::XL);
            ui.label(RichText::new("Install metrics-server to graph live usage.").color(p.muted));
            ui.add_space(space::XL);
        }
        ui.add_space(space::M);

        let requests = share(r.requests);
        let limits = share(r.limits);
        let calm_requests = p.tint(p.accent, p.card, 0.55);
        meter(
            ui,
            &Meter {
                label: "Usage",
                fraction: r.used.map(share),
                color: usage_color,
                share: format!("{:.0}%", r.used.map_or(0.0, share) * 100.0),
                amount: r.used.map_or("no metrics".into(), r.format),
                tip: None,
            },
            p,
        );
        meter(
            ui,
            &Meter {
                label: "Requests",
                fraction: Some(requests),
                color: pressure(requests, calm_requests, p),
                share: format!("{:.0}%", requests * 100.0),
                amount: (r.format)(r.requests),
                tip: Some("What pods have asked for. The scheduler places pods against this.".into()),
            },
            p,
        );
        // Limits are allowed to add up to more than the machines have, so past the whole it is
        // information rather than trouble: written as a multiple, in a neutral colour.
        meter(
            ui,
            &Meter {
                label: "Limits",
                fraction: Some(limits),
                color: p.muted,
                share: if limits >= 2.0 {
                    format!("{limits:.1}×")
                } else {
                    format!("{:.0}%", limits * 100.0)
                },
                amount: (r.format)(r.limits),
                tip: Some("The most pods may use. Limits can add up to more than the nodes have.".into()),
            },
            p,
        );
    });
}

/// Every node's CPU and memory in use, the busiest first.
fn node_card(ui: &mut egui::Ui, nodes: &[NodeUsage], p: &Palette, actions: &mut Vec<Action>) {
    const SHOWN: usize = 8;
    card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(RichText::new("Nodes").size(super::text::L).semibold());
            ui.label(RichText::new("busiest first").color(p.muted));
        });
        ui.add_space(space::S);
        let width = ui.available_width();
        let name_width = (width * 0.25).clamp(90.0, 220.0);
        let gap = space::XL;
        let column = ((width - name_width - 2.0 * gap) / 2.0).max(60.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.add_space(name_width + gap);
            for (i, title) in ["CPU", "Memory"].into_iter().enumerate() {
                ui.allocate_ui(egui::vec2(column + if i == 0 { gap } else { 0.0 }, 16.0), |ui| {
                    ui.set_width(column);
                    ui.label(RichText::new(title).size(11.0).color(p.muted));
                });
            }
        });
        for node in nodes.iter().take(SHOWN) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                let name = ui.allocate_ui(egui::vec2(name_width, 22.0), |ui| {
                    ui.set_width(name_width);
                    super::link(ui, &node.name, p)
                });
                if name.inner {
                    actions.push(Action::Select(ObjRef::new("Node", "", &node.name)));
                }
                ui.add_space(gap);
                node_bar(ui, node.cpu, column, p);
                ui.add_space(gap);
                node_bar(ui, node.memory, column, p);
            });
        }
        if nodes.len() > SHOWN {
            ui.add_space(space::XS);
            if super::link(ui, &format!("and {} more", nodes.len() - SHOWN), p) {
                actions.push(Action::Navigate(Page::Kind("Node".into())));
            }
        }
    });
}

/// A thin bar with its share beside it, for one node and one resource.
fn node_bar(ui: &mut egui::Ui, share: Option<f32>, width: f32, p: &Palette) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 22.0), egui::Sense::hover());
    let label_width = 40.0;
    let bar = egui::Rect::from_x_y_ranges(
        rect.left()..=(rect.right() - label_width),
        (rect.center().y - 3.0)..=(rect.center().y + 3.0),
    );
    match share {
        Some(f) => {
            super::charts::paint_bar(ui, bar, f, pressure(f, p.accent, p), p);
            ui.painter().text(
                egui::pos2(rect.right(), rect.center().y),
                egui::Align2::RIGHT_CENTER,
                format!("{:.0}%", f * 100.0),
                egui::FontId::proportional(super::text::M),
                p.text,
            );
        }
        None => {
            super::charts::paint_bar(ui, bar, 0.0, p.muted, p);
        }
    }
}

/// The pods using the most CPU and the most memory right now.
fn busiest_pods_card(ui: &mut egui::Ui, cpu: &[PodUsage], memory: &[PodUsage], p: &Palette, actions: &mut Vec<Action>) {
    card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new("Busiest pods").size(super::text::L).semibold());
        ui.add_space(space::M);
        let lists: [(RankedList, &[PodUsage]); 2] = [
            (("CPU", |u| u.cpu, cores), cpu),
            (("Memory", |u| u.memory, util::fmt_bytes), memory),
        ];
        ui.columns(2, |cols| {
            for (col, ((title, value, format), pods)) in cols.iter_mut().zip(lists) {
                col.label(
                    RichText::new(title.to_uppercase())
                        .size(super::text::XS)
                        .semibold()
                        .color(p.muted),
                );
                col.add_space(space::XS);
                let top = pods.first().map_or(0.0, value);
                for pod in pods {
                    let fraction = if top > 0.0 { (value(pod) / top) as f32 } else { 0.0 };
                    let amount = format(value(pod));
                    if super::charts::ranked(col, title, &pod.name, &pod.namespace, fraction, &amount, p) {
                        actions.push(Action::Select(ObjRef::new("Pod", &pod.namespace, &pod.name)));
                    }
                }
            }
        });
    });
}

/// The node problems and recent warning events, newest events first.
fn warning_rows(view: &ClusterView, conn: &Connection, nodes: &[Arc<DynamicObject>]) -> Vec<WarningRow> {
    let mut rows: Vec<WarningRow> = Vec::new();
    for n in nodes {
        for c in util::arr_at(n, "/status/conditions") {
            let ty = util::vstr(c, "/type");
            let on = util::vstr(c, "/status") == "True";
            // Distributions add their own informational conditions (e.g. RKE2's EtcdIsVoter), so only
            // the standard kubelet conditions count as problems.
            let bad = match ty {
                "Ready" => !on,
                "MemoryPressure" | "DiskPressure" | "PIDPressure" | "NetworkUnavailable" => on,
                _ => false,
            };
            if bad {
                rows.push(WarningRow {
                    object: format!("Node condition {ty}"),
                    message: util::vstr(c, "/message").to_string(),
                    age: util::ago(util::vstr(c, "/lastTransitionTime")),
                    target: ObjRef::new("Node", "", util::name(n)),
                });
            }
        }
    }
    let mut events: Vec<Arc<DynamicObject>> = conn
        .store("Event")
        .map(|s| s.list())
        .unwrap_or_default()
        .into_iter()
        .filter(|e| util::str_at(e, "/type") == "Warning" && in_namespaces(view, e))
        .collect();
    events.sort_by_cached_key(|e| util::newest_first(columns::event_time(e)));
    for e in events.iter().take(200) {
        let obj = format!(
            "{} {}",
            util::str_at(e, "/involvedObject/kind"),
            util::str_at(e, "/involvedObject/name")
        );
        rows.push(WarningRow {
            object: obj,
            message: util::str_at(e, "/message").to_string(),
            age: util::ago(columns::event_time(e)),
            target: ObjRef::new("Event", util::namespace(e), util::name(e)),
        });
    }

    rows
}

fn warnings(ui: &mut egui::Ui, rows: &[WarningRow], p: &Palette, actions: &mut Vec<Action>) {
    card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(RichText::new("Warnings").semibold().size(super::text::L));
            ui.label(RichText::new(rows.len().to_string()).color(if rows.is_empty() { p.ok } else { p.warning }));
        });
        ui.add_space(space::S);
        if rows.is_empty() {
            ui.label(RichText::new("No issues found").color(p.ok));
            return;
        }
        let headers = [("Object", Some(260.0)), ("Message", None), ("Age", Some(80.0))];
        super::data_table(ui, "warnings", &headers, rows.len(), p, |ui, row, column| {
            let WarningRow {
                object,
                message,
                age,
                target,
            } = &rows[row];
            match column {
                0 => {
                    if super::link(ui, object, p) {
                        actions.push(Action::Select(target.clone()));
                    }
                }
                1 => {
                    ui.add(egui::Label::new(message.as_str()).truncate());
                }
                _ => {
                    ui.label(RichText::new(age).color(p.muted));
                }
            }
        });
    });
}

#[derive(Default)]
pub(crate) struct WorkloadCache {
    namespaces: BTreeSet<String>,
    counts: BTreeMap<&'static str, (StoreVersion, BTreeMap<Health, usize>)>,
    event_revision: Option<StoreVersion>,
    events: Vec<Arc<DynamicObject>>,
}

fn recent_events(events: Vec<Arc<DynamicObject>>, namespaces: &BTreeSet<String>) -> Vec<Arc<DynamicObject>> {
    const LIMIT: usize = 50;
    let mut ranked: Vec<_> = events
        .into_iter()
        .enumerate()
        .filter(|(_, e)| namespaces.is_empty() || namespaces.contains(util::namespace(e)))
        .map(|(i, event)| ((util::newest_first(columns::event_time(&event)), i), event))
        .collect();
    // The store order breaks timestamp ties, including ties at the cutoff.
    if ranked.len() > LIMIT {
        ranked.select_nth_unstable_by_key(LIMIT, |r| r.0);
        ranked.truncate(LIMIT);
    }
    ranked.sort_unstable_by_key(|r| r.0);
    ranked.into_iter().map(|(_, e)| e).collect()
}

impl WorkloadCache {
    fn update(&mut self, conn: &Arc<Connection>, namespaces: &BTreeSet<String>, kinds: &[(&str, &'static str)]) {
        if self.namespaces != *namespaces {
            *self = Self {
                namespaces: namespaces.clone(),
                ..Default::default()
            };
        }
        for &(_, kind) in kinds {
            let Some(store) = conn.store(kind) else {
                self.counts.remove(kind);
                continue;
            };
            let revision = store.version();
            if self.counts.get(kind).is_some_and(|(rev, _)| *rev == revision) {
                continue;
            }
            let mut counts = BTreeMap::new();
            for obj in store.list() {
                if namespaces.is_empty() || namespaces.contains(util::namespace(&obj)) {
                    *counts.entry(workload_health(kind, &obj)).or_default() += 1;
                }
            }
            self.counts.insert(kind, (revision, counts));
        }
        let store = conn.store("Event");
        let revision = store.as_ref().map(|s| s.version());
        if revision != self.event_revision {
            self.events = store.map(|s| recent_events(s.list(), namespaces)).unwrap_or_default();
            self.event_revision = revision;
        }
    }
}

pub fn workloads(
    ui: &mut egui::Ui,
    view: &mut ClusterView,
    conn: &Arc<Connection>,
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    let kinds: [(&str, &str); 7] = [
        ("Pods", "Pod"),
        ("Deployments", "Deployment.apps"),
        ("Daemon Sets", "DaemonSet.apps"),
        ("Stateful Sets", "StatefulSet.apps"),
        ("Replica Sets", "ReplicaSet.apps"),
        ("Jobs", "Job.batch"),
        ("Cron Jobs", "CronJob.batch"),
    ];
    view.workloads.update(conn, &view.namespaces, &kinds);
    let cache = &view.workloads;
    super::scroll_to_edge(ui, space::XL, |ui| {
        let shown: Vec<_> = kinds
            .iter()
            .filter_map(|&(title, key)| Some((title, key, &cache.counts.get(key)?.1)))
            .collect();
        // Every kind on one line when there is room, otherwise at most four to a row, so the
        // cards share the page's width and line up in columns.
        let fit = ((ui.available_width() + super::CARD_GAP) / (WORKLOAD_CARD_MIN + super::CARD_GAP)).floor() as usize;
        let per_row = if fit >= shown.len() { fit } else { fit.min(4) };
        let per_row = per_row.min(shown.len()).max(1);
        for row in shown.chunks(per_row) {
            super::card_columns(ui, per_row, |cols| {
                for (col, &(title, key, counts)) in cols.iter_mut().zip(row) {
                    if workload_card(col, title, key, counts, p) {
                        actions.push(Action::Navigate(Page::Kind(key.into())));
                    }
                }
            });
            super::card_gap(ui);
        }
        workload_events(ui, &cache.events, p, actions);
    });
}

/// The narrowest a workload card gets before the row holds one fewer.
const WORKLOAD_CARD_MIN: f32 = 220.0;
/// The height of a workload card's content.
const WORKLOAD_CARD_HEIGHT: f32 = 128.0;

/// One kind of workload: how many there are, how they are doing and the split between states.
/// The whole card opens the kind's list; returns whether it was clicked.
fn workload_card(ui: &mut egui::Ui, title: &str, key: &str, counts: &BTreeMap<Health, usize>, p: &Palette) -> bool {
    let count: usize = counts.values().sum();
    let of = |health| counts.get(&health).copied().unwrap_or(0);
    let unsettled = count - of(Health::Ok) - of(Health::Neutral);
    let (state, state_color) = if count == 0 {
        ("None".to_string(), p.muted)
    } else if unsettled == 0 {
        ("Healthy".to_string(), p.ok)
    } else {
        let color = if of(Health::Error) > 0 { p.error } else { p.warning };
        (format!("{unsettled} to check"), color)
    };
    let icon = match key {
        "Pod" => super::Icon::Cube,
        "Deployment.apps" => super::Icon::Layers,
        "DaemonSet.apps" => super::Icon::Server,
        "StatefulSet.apps" => super::Icon::Database,
        "ReplicaSet.apps" => super::Icon::Copy,
        "Job.batch" => super::Icon::Play,
        _ => super::Icon::History,
    };

    let frame = super::card_frame(p).show(ui, |ui| {
        ui.set_width(ui.available_width());
        // Room for a legend that takes two lines, so a row of cards is one height.
        ui.set_min_height(WORKLOAD_CARD_HEIGHT);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = space::S;
            let (chip, _) = ui.allocate_exact_size(egui::Vec2::splat(size::CONTROL), egui::Sense::hover());
            ui.painter()
                .rect_filled(chip, radius::M, p.tint(p.accent, p.card, 0.14));
            icon.paint(ui.painter(), chip.center(), 16.0, p.accent);
            ui.add(egui::Label::new(RichText::new(title).color(p.muted)).truncate());
        });
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(count.to_string())
                    .size(super::text::DISPLAY)
                    .semibold()
                    .color(p.text),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(RichText::new(state).size(super::text::S).color(state_color));
            });
        });
        health_bar(ui, counts, p);
        ui.add_space(space::XS);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(space::M, space::XXS);
            for (&health, n) in counts {
                let text = format!("{} {n}", health_label(key, health));
                legend(ui, &text, p.health(health), p);
            }
        });
    });

    let rect = frame.response.rect;
    let response = ui.interact(rect, ui.scope_id().with(("workload-card", key)), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{title} ({count})")));
    if response.hovered() {
        ui.painter().rect_stroke(
            rect,
            super::CARD_RADIUS,
            egui::Stroke::new(1.0, p.accent),
            egui::StrokeKind::Inside,
        );
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

/// A dot and its label as one piece, so a wrapping legend never parts them.
fn legend(ui: &mut egui::Ui, text: &str, color: egui::Color32, p: &Palette) {
    const DOT: f32 = 8.0;
    let font = egui::FontId::proportional(super::text::S);
    let galley = ui.painter().layout_no_wrap(text.to_string(), font, p.muted);
    let size = egui::vec2(DOT + space::XS + galley.size().x, galley.size().y);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::hover());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, text));
    ui.painter()
        .circle_filled(egui::pos2(rect.left() + DOT / 2.0, rect.center().y), DOT / 2.0, color);
    ui.painter()
        .galley(egui::pos2(rect.left() + DOT + space::XS, rect.top()), galley, p.muted);
}

/// The share of each state, as rounded segments. A state with anything in it stays visible however
/// small its share.
fn health_bar(ui: &mut egui::Ui, counts: &BTreeMap<Health, usize>, p: &Palette) {
    const HEIGHT: f32 = 6.0;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), HEIGHT), egui::Sense::hover());
    let total: usize = counts.values().sum();
    if total == 0 {
        ui.painter().rect_filled(rect, HEIGHT / 2.0, p.border);
        return;
    }
    let room = rect.width() - space::XXS * counts.len().saturating_sub(1) as f32;
    let shares: Vec<_> = counts
        .iter()
        .map(|(&health, &n)| (health, (room * n as f32 / total as f32).max(HEIGHT)))
        .collect();
    let scale = room / shares.iter().map(|(_, w)| w).sum::<f32>();
    let mut x = rect.left();
    for (health, width) in shares {
        let segment = egui::Rect::from_min_size(egui::pos2(x, rect.top()), egui::vec2(width * scale, HEIGHT));
        ui.painter().rect_filled(segment, HEIGHT / 2.0, p.health(health));
        x = segment.right() + space::XXS;
    }
}

/// Recent events, like the bottom of Lens' workloads overview.
fn workload_events(ui: &mut egui::Ui, events: &[Arc<DynamicObject>], p: &Palette, actions: &mut Vec<Action>) {
    card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        let warnings = events.iter().filter(|e| util::str_at(e, "/type") == "Warning").count();
        ui.horizontal(|ui| {
            ui.label(RichText::new("Events").semibold().size(super::text::L));
            if warnings > 0 {
                let noun = if warnings == 1 { "warning" } else { "warnings" };
                super::pill(ui, &format!("{warnings} {noun}"), p.warning, p);
            }
        });
        ui.add_space(space::S);
        if events.is_empty() {
            ui.label(RichText::new("No recent events").color(p.muted));
            return;
        }
        let headers = [
            ("Type", Some(100.0)),
            ("Object", Some(280.0)),
            ("Message", None),
            ("Last Seen", Some(90.0)),
        ];
        super::data_table(ui, "recent-events", &headers, events.len(), p, |ui, row, column| {
            let e = &events[row];
            match column {
                0 => {
                    let ty = util::str_at(e, "/type");
                    let color = if ty == "Warning" { p.warning } else { p.muted };
                    super::pill(ui, ty, color, p);
                }
                1 => {
                    let object = format!(
                        "{} {}",
                        util::str_at(e, "/involvedObject/kind"),
                        util::str_at(e, "/involvedObject/name")
                    );
                    if super::link(ui, &object, p) {
                        actions.push(Action::Select(ObjRef::new("Event", util::namespace(e), util::name(e))));
                    }
                }
                2 => {
                    let message = util::str_at(e, "/message");
                    ui.add(egui::Label::new(message).truncate());
                }
                _ => {
                    ui.label(RichText::new(util::ago(columns::event_time(e))).color(p.muted));
                }
            }
        });
    });
}

fn workload_health(key: &str, o: &DynamicObject) -> Health {
    match key {
        "Pod" => match util::str_at(o, "/status/phase") {
            "Running" | "Succeeded" => {
                let s = util::pod_status(o);
                if util::status_health(&s) == Health::Error {
                    Health::Error
                } else {
                    Health::Ok
                }
            }
            "Pending" => Health::Pending,
            "Failed" => Health::Error,
            _ => Health::Warning,
        },
        "Job.batch" => {
            if util::i64_at(o, "/status/failed").unwrap_or(0) > 0 {
                Health::Error
            } else if util::i64_at(o, "/status/succeeded").unwrap_or(0) > 0 {
                Health::Ok
            } else {
                Health::Pending
            }
        }
        "CronJob.batch" => {
            if util::get(o, "/spec/suspend").and_then(|v| v.as_bool()).unwrap_or(false) {
                Health::Neutral
            } else {
                Health::Ok
            }
        }
        "DaemonSet.apps" => {
            let want = util::i64_at(o, "/status/desiredNumberScheduled").unwrap_or(0);
            let ready = util::i64_at(o, "/status/numberReady").unwrap_or(0);
            if ready >= want { Health::Ok } else { Health::Pending }
        }
        _ => {
            let want = util::i64_at(o, "/spec/replicas").unwrap_or(1);
            let ready = util::i64_at(o, "/status/readyReplicas").unwrap_or(0);
            if ready >= want {
                Health::Ok
            } else if ready == 0 && want > 0 {
                Health::Error
            } else {
                Health::Pending
            }
        }
    }
}

fn health_label(key: &str, h: Health) -> &'static str {
    match (key, h) {
        ("Pod", Health::Ok) => "Running",
        ("Pod", Health::Pending) => "Pending",
        ("Pod", Health::Error) => "Failed",
        ("Job.batch", Health::Ok) => "Succeeded",
        ("Job.batch", Health::Pending) => "Running",
        ("CronJob.batch", Health::Neutral) => "Suspended",
        ("CronJob.batch", Health::Ok) => "Scheduled",
        (_, Health::Ok) => "Ready",
        (_, Health::Pending) => "Progressing",
        (_, Health::Error) => "Unavailable",
        (_, Health::Warning) => "Unknown",
        (_, Health::Neutral) => "Other",
    }
}

pub fn forwards(
    ui: &mut egui::Ui,
    cluster_id: &str,
    forwards: &[Forward],
    settings: &crate::settings::Settings,
    p: &Palette,
    actions: &mut Vec<Action>,
    body_height: f32,
) {
    let initial_actions = actions.len();
    let saved = settings
        .port_forwards
        .get(cluster_id)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut rows: Vec<(crate::settings::SavedForward, Option<&Forward>)> = saved
        .iter()
        .map(|saved| {
            let live = forwards
                .iter()
                .find(|f| f.cluster_id == cluster_id && f.local_port == saved.local_port);
            (saved.clone(), live)
        })
        .collect();
    for live in forwards.iter().filter(|f| f.cluster_id == cluster_id) {
        if !rows.iter().any(|(saved, _)| saved.local_port == live.local_port) {
            rows.push((
                crate::settings::SavedForward {
                    target: live.target,
                    namespace: live.namespace.clone(),
                    name: live.name.clone(),
                    remote_port: live.remote_port,
                    local_port: live.local_port,
                    active: true,
                },
                Some(live),
            ));
        }
    }
    let selection_id = egui::Id::unique(("forward_group_selection", cluster_id));
    let mut selected: Vec<crate::settings::SavedForward> =
        ui.ctx().data_mut(|d| d.get_temp(selection_id).unwrap_or_default());
    selected = selected
        .into_iter()
        .filter_map(|item| {
            rows.iter()
                .find(|(row, _)| {
                    row.local_port == item.local_port
                        && row.target == item.target
                        && row.namespace == item.namespace
                        && row.name == item.name
                        && row.remote_port == item.remote_port
                })
                .map(|(row, _)| row.clone())
        })
        .collect();
    if let Some(groups) = settings.forward_groups.get(cluster_id)
        && !groups.is_empty()
    {
        const GROUP_PAGE_SIZE: usize = 5;
        let page_id = egui::Id::unique(("forward_groups_page", cluster_id));
        let page_count = groups.len().div_ceil(GROUP_PAGE_SIZE);
        let mut page = ui
            .ctx()
            .data_mut(|d| d.get_temp::<usize>(page_id).unwrap_or_default())
            .min(page_count - 1);
        let start = page * GROUP_PAGE_SIZE;
        let visible_groups = &groups[start..(start + GROUP_PAGE_SIZE).min(groups.len())];
        ui.label(RichText::new("Saved groups").strong());
        ui.add_space(super::space::S);
        super::card(ui, p, |ui| {
            let headers = [("Name", None), ("Connections", Some(130.0)), ("", Some(280.0))];
            super::data_table(
                ui,
                "forward_groups",
                &headers,
                visible_groups.len(),
                p,
                |ui, row, column| {
                    let group = &visible_groups[row];
                    match column {
                        0 => {
                            ui.add(egui::Label::new(&group.name).truncate())
                                .on_hover_text(&group.name);
                        }
                        1 => {
                            ui.label(RichText::new(group.forwards.len().to_string()).color(p.muted));
                        }
                        _ => {
                            if super::tool_button(ui, "Show", p).clicked() {
                                actions.push(Action::ShowForwardGroup(cluster_id.to_string(), group.clone()));
                            }
                            if super::tool_button(ui, "Resume", p).clicked() {
                                actions.push(Action::ResumeForwardGroup(cluster_id.to_string(), group.clone()));
                            }
                            if super::tool_button(ui, "Delete", p).clicked() {
                                actions.push(Action::DeleteForwardGroup(cluster_id.to_string(), group.name.clone()));
                            }
                        }
                    }
                },
            );
            if page_count > 1 {
                ui.add_space(super::space::S);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "{}–{} of {} groups",
                            start + 1,
                            start + visible_groups.len(),
                            groups.len()
                        ))
                        .color(p.muted),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add_enabled_ui(page + 1 < page_count, |ui| super::tool_button(ui, "Next", p))
                            .inner
                            .clicked()
                        {
                            page += 1;
                        }
                        ui.label(RichText::new(format!("{} / {}", page + 1, page_count)).color(p.muted));
                        if ui
                            .add_enabled_ui(page > 0, |ui| super::tool_button(ui, "Previous", p))
                            .inner
                            .clicked()
                        {
                            page -= 1;
                        }
                    });
                });
            }
        });
        ui.ctx().data_mut(|d| d.insert_temp(page_id, page));
        ui.add_space(super::space::M);
    }
    if !rows.is_empty() {
        ui.horizontal(|ui| {
            ui.label(format!("{} selected", selected.len()));
            let active: Vec<_> = selected.iter().filter(|f| f.active).map(|f| f.local_port).collect();
            let inactive: Vec<_> = selected.iter().filter(|f| !f.active).cloned().collect();
            if ui
                .add_enabled_ui(!active.is_empty(), |ui| super::tool_button(ui, "Pause", p))
                .inner
                .clicked()
            {
                actions.push(Action::PauseSelectedForwards(cluster_id.to_string(), active));
            }
            if ui
                .add_enabled_ui(!inactive.is_empty(), |ui| super::tool_button(ui, "Resume", p))
                .inner
                .clicked()
            {
                actions.push(Action::ApplyForwardGroup(cluster_id.to_string(), inactive));
            }
            if ui
                .add_enabled_ui(!selected.is_empty(), |ui| super::tool_button(ui, "Delete", p))
                .inner
                .clicked()
            {
                actions.push(Action::DeleteSelectedForwards(
                    cluster_id.to_string(),
                    selected.iter().map(|f| f.local_port).collect(),
                ));
            }

            if ui
                .add_enabled_ui(
                    !selected.is_empty()
                        && settings
                            .forward_groups
                            .get(cluster_id)
                            .is_some_and(|groups| !groups.is_empty()),
                    |ui| super::tool_button(ui, "Add to group", p),
                )
                .inner
                .clicked()
            {
                actions.push(Action::AddToForwardGroup(cluster_id.to_string(), selected.clone()));
            }
            if ui
                .add_enabled_ui(!selected.is_empty(), |ui| super::tool_button(ui, "Save group", p))
                .inner
                .clicked()
            {
                actions.push(Action::SaveForwardGroup(cluster_id.to_string(), selected.clone()));
            }
        });
        ui.add_space(super::space::S);
    }
    if rows.is_empty() {
        ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), body_height), egui::Layout::top_down(egui::Align::Center), |ui| {
            ui.set_min_height(body_height);
            super::empty(
                ui,
                "No port forwards",
                "Start one from a pod or service: open its details and choose Forward on a port. Paused forwards stay here until you delete them.",
                p,
            );
        });
        return;
    }
    let headers = [
        ("", Some(40.0)),
        ("Name", None),
        ("Namespace", Some(150.0)),
        ("Kind", Some(90.0)),
        ("Pod Port", Some(90.0)),
        ("Local Port", Some(100.0)),
        ("Status", Some(200.0)),
        ("", Some(280.0)),
    ];
    let mut all_checked = selected.len() == rows.len();
    let was_all_checked = all_checked;
    super::card(ui, p, |ui| {
        ui.set_min_height((body_height - 2.0 * super::space::L).max(220.0));
        super::data_table_with_selection(
            ui,
            "forwards",
            &headers,
            rows.len(),
            p,
            Some(&mut all_checked),
            |ui, row, column| {
                let (saved, live) = &rows[row];
                let key = if saved.target == Target::Pod { "Pod" } else { "Service" };
                if column == 0 {
                    let mut checked = selected.contains(saved);
                    if super::checkbox_centered(
                        ui,
                        &mut checked,
                        &format!("Select {}/{} port {}", saved.namespace, saved.name, saved.local_port),
                        p,
                    )
                    .changed()
                    {
                        selected.retain(|item| item != saved);
                        if checked {
                            selected.push(saved.clone());
                        }
                    }
                    return;
                }
                match column - 1 {
                    0 => {
                        if super::link(ui, &saved.name, p) {
                            actions.push(Action::Select(ObjRef::new(key, &saved.namespace, &saved.name)));
                        }
                    }
                    1 => {
                        ui.label(RichText::new(&saved.namespace).color(p.muted));
                    }
                    2 => {
                        ui.label(key.to_lowercase());
                    }
                    3 => {
                        ui.label(saved.remote_port.to_string());
                    }
                    4 => {
                        ui.label(saved.local_port.to_string());
                    }
                    5 => {
                        if !saved.active {
                            super::pill(ui, "Inactive", p.muted, p);
                        } else if let Some(forward) = live {
                            match forward.state() {
                                ForwardState::Active => {
                                    let text = format!("Listening · {} open", forward.connections.lock().unwrap());
                                    super::pill(ui, &text, p.ok, p).on_hover_text(
                                    "The local port is listening. This does not check that the target pod is still reachable.",
                                );
                                }
                                ForwardState::Error(e) => {
                                    super::pill(ui, "Error", p.error, p).on_hover_text(e);
                                }
                            }
                        } else {
                            super::pill(ui, "Starting…", p.warning, p);
                        }
                    }
                    _ => {
                        if let Some(forward) = live
                            && super::tool_button(ui, "Open", p).clicked()
                        {
                            actions.push(Action::OpenUrl(forward.url()));
                        }
                        if saved.active {
                            if super::tool_button(ui, "Pause", p).clicked() {
                                actions.push(Action::PauseForward(cluster_id.to_string(), saved.local_port));
                            }
                        } else if super::tool_button(ui, "Resume", p).clicked() {
                            actions.push(Action::ResumeForward(cluster_id.to_string(), saved.clone()));
                        }
                        if super::tool_button(ui, "Delete", p).clicked() {
                            actions.push(Action::DeleteForward(cluster_id.to_string(), saved.local_port));
                        }
                    }
                }
            },
        );
    });
    if all_checked != was_all_checked {
        selected = if all_checked {
            rows.iter().map(|(saved, _)| saved.clone()).collect()
        } else {
            Vec::new()
        };
    }
    if actions[initial_actions..].iter().any(|action| {
        matches!(
            action,
            Action::ShowForwardGroup(..)
                | Action::SaveForwardGroup(..)
                | Action::AddToForwardGroup(..)
                | Action::ResumeForwardGroup(..)
                | Action::DeleteForwardGroup(..)
                | Action::ApplyForwardGroup(..)
                | Action::PauseSelectedForwards(..)
                | Action::DeleteSelectedForwards(..)
                | Action::PauseForward(..)
                | Action::ResumeForward(..)
                | Action::DeleteForward(..)
                | Action::OpenUrl(..)
                | Action::Select(..)
        )
    }) {
        selected.clear();
    }
    ui.ctx().data_mut(|d| d.insert_temp(selection_id, selected));
}

#[cfg(test)]
mod workload_tests {
    use super::*;

    #[test]
    fn recent_events_filter_before_limit_and_preserve_equal_time_order() {
        let events = (0..120)
            .map(|i| {
                let ns = if i % 2 == 0 { "other" } else { "shop" };
                let time = if i == 119 {
                    "2026-01-01T00:00:00.500Z"
                } else {
                    "2026-01-01T00:00:00Z"
                };
                Arc::new(
                    serde_json::from_value(
                        serde_json::json!({"metadata":{"name":i.to_string(),"namespace":ns},"eventTime":time}),
                    )
                    .unwrap(),
                )
            })
            .collect();
        let rows = recent_events(events, &BTreeSet::from(["shop".into()]));
        assert_eq!(rows.len(), 50);
        assert_eq!(util::name(&rows[0]), "119");
        assert_eq!(util::name(&rows[1]), "1");
        assert_eq!(util::name(&rows[49]), "97");
    }
}
