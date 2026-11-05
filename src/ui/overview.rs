//! Cluster overview, workloads overview and the port forwarding page.

use super::space;
use std::collections::BTreeMap;
use std::sync::Arc;

use eframe::egui::{self, RichText};
use kube::api::DynamicObject;

use super::card;
use crate::app::{Action, ClusterView, ObjRef};
use crate::k8s::columns;
use crate::k8s::conn::Connection;
use crate::k8s::kinds::Page;
use crate::k8s::portforward::{Forward, ForwardState, Target};
use crate::k8s::util::{self, Health};
use crate::theme::Palette;

fn in_namespaces(view: &ClusterView, obj: &DynamicObject) -> bool {
    view.namespaces.is_empty() || view.namespaces.contains(util::namespace(obj))
}

pub fn cluster(
    ui: &mut egui::Ui,
    view: &mut ClusterView,
    conn: &Arc<Connection>,
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    let nodes = conn.store("Node").map(|s| s.list()).unwrap_or_default();
    let pods = conn.store("Pod").map(|s| s.list()).unwrap_or_default();
    let metrics = conn.metrics.read().unwrap();

    let (mut cap_cpu, mut cap_mem) = (0.0, 0.0);
    for n in &nodes {
        cap_cpu += util::cpu_millis(util::str_at(n, "/status/allocatable/cpu"));
        cap_mem += util::bytes(util::str_at(n, "/status/allocatable/memory"));
    }
    let active: Vec<&Arc<DynamicObject>> = pods
        .iter()
        .filter(|p| !matches!(util::str_at(p, "/status/phase"), "Succeeded" | "Failed"))
        .collect();
    let req_cpu: f64 = active.iter().map(|p| util::pod_resource(p, "requests", "cpu")).sum();
    let req_mem: f64 = active.iter().map(|p| util::pod_resource(p, "requests", "memory")).sum();
    let lim_cpu: f64 = active.iter().map(|p| util::pod_resource(p, "limits", "cpu")).sum();
    let lim_mem: f64 = active.iter().map(|p| util::pod_resource(p, "limits", "memory")).sum();
    let used_cpu: f64 = metrics.nodes.values().map(|u| u.cpu).sum();
    let used_mem: f64 = metrics.nodes.values().map(|u| u.memory).sum();
    let have_usage = !metrics.nodes.is_empty();
    drop(metrics);

    let ready_nodes = nodes
        .iter()
        .filter(|n| columns::node_status(n).starts_with("Ready"))
        .count();
    let running = pods
        .iter()
        .filter(|p| util::str_at(p, "/status/phase") == "Running")
        .count();
    let namespaces = conn.namespaces().len();
    let warning_events = conn
        .store("Event")
        .map(|s| {
            s.list()
                .iter()
                .filter(|e| util::str_at(e, "/type") == "Warning")
                .count()
        })
        .unwrap_or(0);

    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        ui.columns(4, |cols| {
            let ok_or = |good: bool| if good { p.ok } else { p.warning };
            stat(
                &mut cols[0],
                "Nodes",
                &format!("{ready_nodes}/{}", nodes.len()),
                "ready",
                ok_or(ready_nodes == nodes.len()),
                p,
            );
            stat(
                &mut cols[1],
                "Pods",
                &running.to_string(),
                &format!("running of {} total", pods.len()),
                p.accent,
                p,
            );
            stat(
                &mut cols[2],
                "Namespaces",
                &namespaces.to_string(),
                "in the cluster",
                p.accent,
                p,
            );
            stat(
                &mut cols[3],
                "Warnings",
                &warning_events.to_string(),
                "warning events",
                ok_or(warning_events == 0),
                p,
            );
        });
        ui.add_space(space::M);
        ui.columns(2, |cols| {
            let pct = |v: f64, cap: f64| if cap > 0.0 { v / cap } else { 0.0 };
            let fmt_pct = |v: f64, cap: f64| format!("{:.0}%", pct(v, cap) * 100.0);
            resource_card(
                &mut cols[0],
                "CPU",
                &format!("{} cores allocatable", util::fmt_cpu(cap_cpu)),
                [
                    (
                        have_usage.then_some(pct(used_cpu, cap_cpu)),
                        fmt_pct(used_cpu, cap_cpu),
                        format!("Usage · {}", util::fmt_cpu(used_cpu)),
                    ),
                    (
                        Some(pct(req_cpu, cap_cpu)),
                        fmt_pct(req_cpu, cap_cpu),
                        format!("Requests · {}", util::fmt_cpu(req_cpu)),
                    ),
                    (
                        Some(pct(lim_cpu, cap_cpu)),
                        fmt_pct(lim_cpu, cap_cpu),
                        format!("Limits · {}", util::fmt_cpu(lim_cpu)),
                    ),
                ],
                p,
            );
            resource_card(
                &mut cols[1],
                "Memory",
                &format!("{} allocatable", util::fmt_bytes(cap_mem)),
                [
                    (
                        have_usage.then_some(pct(used_mem, cap_mem)),
                        fmt_pct(used_mem, cap_mem),
                        format!("Usage · {}", util::fmt_bytes(used_mem)),
                    ),
                    (
                        Some(pct(req_mem, cap_mem)),
                        fmt_pct(req_mem, cap_mem),
                        format!("Requests · {}", util::fmt_bytes(req_mem)),
                    ),
                    (
                        Some(pct(lim_mem, cap_mem)),
                        fmt_pct(lim_mem, cap_mem),
                        format!("Limits · {}", util::fmt_bytes(lim_mem)),
                    ),
                ],
                p,
            );
        });
        ui.add_space(space::M);
        warnings(ui, view, conn, &nodes, p, actions);
    });
}

/// A stat tile: small caption, big value, and a coloured accent edge.
fn stat(ui: &mut egui::Ui, label: &str, value: &str, caption: &str, color: egui::Color32, p: &Palette) {
    let r = card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        ui.label(
            RichText::new(label.to_uppercase())
                .size(11.0)
                .strong()
                .extra_letter_spacing(0.6)
                .color(p.muted),
        );
        ui.add_space(space::XXS);
        ui.label(RichText::new(value).size(28.0).strong().color(p.text));
        ui.label(RichText::new(caption).size(12.0).color(p.muted));
        ui.min_rect()
    });
    let edge = egui::Rect::from_min_size(r.min - egui::vec2(16.0, 16.0), egui::vec2(3.0, r.height() + 32.0));
    ui.painter()
        .rect_filled(edge.shrink2(egui::vec2(0.0, 12.0)), 2.0, color);
}

/// Usage, requests and limits as three rings. A `None` fraction means no data (no metrics-server).
fn resource_card(
    ui: &mut egui::Ui,
    title: &str,
    subtitle: &str,
    rings: [(Option<f64>, String, String); 3],
    p: &Palette,
) {
    card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(RichText::new(title).size(16.0).strong());
            ui.label(RichText::new(subtitle).color(p.muted));
        });
        ui.add_space(space::M);
        ui.columns(3, |cols| {
            let colors = [p.accent, p.ok, p.pending];
            for (i, (fraction, value, caption)) in rings.into_iter().enumerate() {
                cols[i].vertical_centered(|ui| match fraction {
                    Some(f) => {
                        let color = if f > 0.9 {
                            p.error
                        } else if f > 0.75 {
                            p.warning
                        } else {
                            colors[i]
                        };
                        super::ring(ui, f as f32, color, &value, &caption, p);
                    }
                    None => super::ring(ui, 0.0, p.muted, "—", "Usage · no metrics", p),
                });
            }
        });
    });
}

fn warnings(
    ui: &mut egui::Ui,
    view: &ClusterView,
    conn: &Connection,
    nodes: &[Arc<DynamicObject>],
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    let mut rows: Vec<(String, String, String, ObjRef)> = Vec::new();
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
                rows.push((
                    format!("Node condition {ty}"),
                    util::vstr(c, "/message").to_string(),
                    util::ago(util::vstr(c, "/lastTransitionTime")),
                    ObjRef::new("Node", "", util::name(n)),
                ));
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
    events.sort_by_key(|e| std::cmp::Reverse(columns::event_time(e).to_string()));
    for e in events.iter().take(200) {
        let obj = format!(
            "{} {}",
            util::str_at(e, "/involvedObject/kind"),
            util::str_at(e, "/involvedObject/name")
        );
        rows.push((
            obj,
            util::str_at(e, "/message").to_string(),
            util::ago(columns::event_time(e)),
            ObjRef::new("Event", util::namespace(e), util::name(e)),
        ));
    }

    card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(RichText::new("Warnings").strong().size(15.0));
            ui.label(RichText::new(rows.len().to_string()).color(if rows.is_empty() { p.ok } else { p.warning }));
        });
        ui.add_space(space::S);
        if rows.is_empty() {
            ui.label(RichText::new("No issues found").color(p.ok));
            return;
        }
        let headers = [("Object", Some(260.0)), ("Message", None), ("Age", Some(80.0))];
        super::data_table(ui, "warnings", &headers, rows.len(), p, |ui, row, column| {
            let (object, message, age, target) = &rows[row];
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
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        // Fixed-size cards in rows; a wrapped layout would stagger cards of different heights.
        let per_row = ((ui.available_width() + 12.0) / 262.0).floor().max(1.0) as usize;
        for row in kinds.chunks(per_row) {
            ui.horizontal_top(|ui| {
                for &(title, key) in row {
                    if conn.resource(key).is_none() {
                        continue;
                    }
                    let items: Vec<Arc<DynamicObject>> = conn
                        .store(key)
                        .map(|s| s.list())
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|o| in_namespaces(view, o))
                        .collect();
                    let mut counts: BTreeMap<Health, usize> = BTreeMap::new();
                    for o in &items {
                        *counts.entry(workload_health(key, o)).or_default() += 1;
                    }
                    ui.vertical(|ui| {
                        ui.set_width(250.0);
                        card(ui, p, |ui| {
                            ui.set_min_size(egui::vec2(222.0, 110.0));
                            let title_text = RichText::new(format!("{title} ({})", items.len()))
                                .strong()
                                .size(15.0)
                                .color(p.accent);
                            if ui
                                .add(egui::Label::new(title_text).sense(egui::Sense::click()))
                                .clicked()
                            {
                                actions.push(Action::Navigate(Page::Kind(key.into())));
                            }
                            ui.add_space(space::S);
                            let total = items.len().max(1) as f32;
                            let width = ui.available_width();
                            let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 12.0), egui::Sense::hover());
                            let mut x = rect.left();
                            if items.is_empty() {
                                ui.painter().rect_filled(rect, 3.0, p.border);
                            }
                            for (h, n) in &counts {
                                let w = rect.width() * (*n as f32 / total);
                                let r =
                                    egui::Rect::from_min_size(egui::pos2(x, rect.top()), egui::vec2(w, rect.height()));
                                ui.painter().rect_filled(r, 0.0, p.health(*h));
                                x += w;
                            }
                            ui.add_space(space::XS);
                            for (h, n) in counts {
                                ui.horizontal(|ui| {
                                    super::dot(ui, p.health(h));
                                    ui.label(format!("{}: {n}", health_label(key, h)));
                                });
                            }
                        });
                    });
                }
            });
            ui.add_space(space::S);
        }
        ui.add_space(space::S);
        // Recent events, like the bottom of Lens' workloads overview.
        let mut events: Vec<Arc<DynamicObject>> = conn
            .store("Event")
            .map(|s| s.list())
            .unwrap_or_default()
            .into_iter()
            .filter(|e| in_namespaces(view, e))
            .collect();
        events.sort_by_key(|e| std::cmp::Reverse(columns::event_time(e).to_string()));
        card(ui, p, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("Events").strong().size(15.0));
            ui.add_space(space::S);
            if events.is_empty() {
                ui.label(RichText::new("No recent events").color(p.muted));
                return;
            }
            let events = &events[..events.len().min(50)];
            let headers = [
                ("Type", Some(90.0)),
                ("Object", Some(260.0)),
                ("Message", None),
                ("Last Seen", Some(90.0)),
            ];
            super::data_table(ui, "recent-events", &headers, events.len(), p, |ui, row, column| {
                let e = &events[row];
                match column {
                    0 => {
                        let ty = util::str_at(e, "/type");
                        ui.label(RichText::new(ty).color(if ty == "Warning" { p.warning } else { p.muted }));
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
                        ui.add(egui::Label::new(util::str_at(e, "/message")).truncate());
                    }
                    _ => {
                        ui.label(RichText::new(util::ago(columns::event_time(e))).color(p.muted));
                    }
                }
            });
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

pub fn forwards(ui: &mut egui::Ui, cluster_id: &str, forwards: &[Forward], p: &Palette, actions: &mut Vec<Action>) {
    let mine: Vec<(usize, &Forward)> = forwards
        .iter()
        .enumerate()
        .filter(|(_, f)| f.cluster_id == cluster_id)
        .collect();
    if mine.is_empty() {
        super::empty(
            ui,
            "No port forwards",
            "Start one from a pod or service: open its details and choose Forward on a port.",
            p,
        );
        return;
    }
    let headers = [
        ("Name", None),
        ("Namespace", Some(150.0)),
        ("Kind", Some(90.0)),
        ("Pod Port", Some(90.0)),
        ("Local Port", Some(100.0)),
        ("Status", Some(200.0)),
        ("", Some(220.0)),
    ];
    super::card(ui, p, |ui| {
        super::data_table(ui, "forwards", &headers, mine.len(), p, |ui, row, column| {
            let (i, f) = mine[row];
            let key = if f.target == Target::Pod { "Pod" } else { "Service" };
            match column {
                0 => {
                    if super::link(ui, &f.name, p) {
                        actions.push(Action::Select(ObjRef::new(key, &f.namespace, &f.name)));
                    }
                }
                1 => {
                    ui.label(RichText::new(&f.namespace).color(p.muted));
                }
                2 => {
                    ui.label(key.to_lowercase());
                }
                3 => {
                    ui.label(f.remote_port.to_string());
                }
                4 => {
                    ui.label(f.local_port.to_string());
                }
                5 => match f.state() {
                    ForwardState::Active => {
                        let text = format!("Active · {} connections", f.connections.lock().unwrap());
                        super::pill(ui, &text, p.ok, p);
                    }
                    ForwardState::Error(e) => {
                        super::pill(ui, "Error", p.error, p).on_hover_text(e);
                    }
                },
                _ => {
                    if super::tool_button(ui, "Open", p).clicked() {
                        actions.push(Action::OpenUrl(f.url()));
                    }
                    if super::tool_button(ui, "Copy URL", p).clicked() {
                        ui.ctx().copy_text(f.url());
                    }
                    if super::tool_button(ui, "Stop", p).clicked() {
                        actions.push(Action::StopForward(i));
                    }
                }
            }
        });
    });
}
