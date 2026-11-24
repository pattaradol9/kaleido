//! The Istio dashboard: the mesh at a glance. What runs comes from the cluster's own objects; how
//! the control plane and the gateways are doing comes from their metrics, read every few seconds
//! while the page is open (see [`crate::k8s::istio_metrics`]).

use std::collections::BTreeMap;
use std::sync::Arc;

use eframe::egui::{self, RichText};

use super::space;
use crate::app::{Action, ClusterView, ObjRef};
use crate::k8s::conn::Connection;
use crate::k8s::istio::{self, Binding, Mesh};
use crate::k8s::istio_metrics::{self as metrics, Point, Poller, Target};
use crate::k8s::util;
use crate::theme::Palette;
use crate::theme::Weight as _;

#[derive(Default)]
pub struct DashboardState {
    poller: Poller,
    mesh: Mesh,
    /// What the mesh was built from, so it is rebuilt only when the cluster changes.
    key: Option<u64>,
}

/// What one frame shows, copied out of the poller so its lock is held only briefly.
struct Snapshot {
    latest: Option<Point>,
    requests: Vec<f32>,
    pushes: Vec<f32>,
    gauges: BTreeMap<String, f64>,
    istiod_pods: usize,
    gateway_pods: usize,
    failures: Vec<(Target, String)>,
    rounds: u64,
    updated: Option<jiff::Timestamp>,
}

impl Snapshot {
    fn gauge(&self, key: &str) -> Option<f64> {
        self.gauges.get(key).copied()
    }

    fn rate(&self, key: &str) -> Option<f64> {
        self.latest.as_ref().map(|p| p.rate(key))
    }
}

fn snapshot(poller: &Poller) -> Snapshot {
    poller.with(|f| {
        let series = |key: &str| f.history.iter().map(|p| p.rate(key) as f32).collect();
        Snapshot {
            latest: f.history.back().cloned(),
            requests: series("req"),
            pushes: series("pushes"),
            gauges: f.gauges.clone(),
            istiod_pods: f.istiod_pods,
            gateway_pods: f.gateway_pods,
            failures: f.failures.clone(),
            rounds: f.rounds,
            updated: f.updated,
        }
    })
}

pub fn show(
    ui: &mut egui::Ui,
    view: &mut ClusterView,
    conn: &Arc<Connection>,
    settings: &crate::settings::Settings,
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    let state = &mut view.istio_dashboard;
    let key = istio::fingerprint(conn);
    if state.key != Some(key) {
        state.mesh = istio::discover_in(conn);
        state.key = Some(key);
    }
    if state.mesh.planes.is_empty() {
        super::istio::istio_install_guide(ui, conn, settings, p, actions);
        return;
    }
    state.poller.ensure(conn, ui.ctx());
    conn.ensure_metrics();
    let s = snapshot(&state.poller);
    let mesh = &state.mesh;

    super::scroll_to_edge(ui, space::XL, |ui| {
        source_line(ui, conn, &s, p);
        problems(ui, &s, p);
        ui.add_space(space::S);
        tiles(ui, mesh, &s, p);
        super::card_gap(ui);
        super::card_columns(ui, 2, |cols| {
            requests_card(&mut cols[0], &s, p);
            pushes_card(&mut cols[1], &s, p);
        });
        super::card_gap(ui);
        super::card_columns(ui, 2, |cols| {
            control_plane_card(&mut cols[0], mesh, &s, p);
            versions_card(&mut cols[1], mesh, &s, p);
        });
        if s.gateway_pods > 0 {
            super::card_gap(ui);
            services_card(ui, &s, p, actions);
            super::card_gap(ui);
            super::card_columns(ui, 2, |cols| {
                codes_card(&mut cols[0], &s, p);
                flags_card(&mut cols[1], &s, p);
            });
            super::card_gap(ui);
            gateways_card(ui, conn, mesh, &s, p, actions);
        }
    });
}

/// Where the figures come from and how fresh they are.
fn source_line(ui: &mut egui::Ui, conn: &Connection, s: &Snapshot, p: &Palette) {
    let text = if conn.is_offline() {
        "Live Istio metrics need a connected cluster; what runs is shown from the cluster's objects.".to_string()
    } else {
        let fresh = match s.updated {
            Some(at) => format!(
                "updated {} ago",
                util::human_duration((util::now() - at).get_seconds().max(0))
            ),
            None => "reading…".into(),
        };
        format!(
            "From istiod ({} pod{}) and {} gateway pod{}, every {} s, through the API server · {fresh}",
            s.istiod_pods,
            if s.istiod_pods == 1 { "" } else { "s" },
            s.gateway_pods,
            if s.gateway_pods == 1 { "" } else { "s" },
            metrics::INTERVAL.as_secs(),
        )
    };
    ui.label(RichText::new(text).size(12.0).color(p.muted));
}

/// Pods that could not be read, with the likely reason first.
fn problems(ui: &mut egui::Ui, s: &Snapshot, p: &Palette) {
    if s.failures.is_empty() {
        return;
    }
    ui.add_space(space::S);
    let forbidden = s
        .failures
        .iter()
        .any(|(_, e)| e.to_ascii_lowercase().contains("forbidden"));
    let summary = if forbidden {
        format!(
            "Couldn't read {} pod{}: reading metrics needs permission to get pods/proxy.",
            s.failures.len(),
            if s.failures.len() == 1 { "" } else { "s" }
        )
    } else {
        format!(
            "Couldn't read {} pod{}; their figures are left out.",
            s.failures.len(),
            if s.failures.len() == 1 { "" } else { "s" }
        )
    };
    ui.add(egui::Label::new(RichText::new(summary).color(p.warning)).wrap());
    egui::CollapsingHeader::new("Details")
        .id_salt("istio-dashboard-failures")
        .show(ui, |ui| {
            for (target, error) in &s.failures {
                ui.add(
                    egui::Label::new(RichText::new(format!("{}: {error}", target.key())).size(12.0))
                        .wrap()
                        .selectable(true),
                );
            }
        });
}

fn per_second(v: f64) -> String {
    if v >= 1000.0 {
        format!("{:.1}k/s", v / 1000.0)
    } else if v >= 10.0 || v == 0.0 {
        format!("{v:.0}/s")
    } else if v >= 0.1 {
        format!("{v:.1}/s")
    } else {
        format!("{v:.2}/s")
    }
}

fn per_minute(v: f64) -> String {
    let m = v * 60.0;
    if m >= 10.0 || m == 0.0 {
        format!("{m:.0}/min")
    } else {
        format!("{m:.1}/min")
    }
}

fn share(part: f64, whole: f64) -> f64 {
    if whole > 0.0 { part / whole } else { 0.0 }
}

fn percent(f: f64) -> String {
    if f > 0.0 && f < 0.001 {
        "<0.1%".into()
    } else {
        format!("{:.1}%", f * 100.0)
    }
}

/// A duration in seconds as "12 ms" or "1.4 s".
fn seconds(v: f64) -> String {
    if v < 0.001 {
        "<1 ms".into()
    } else if v < 1.0 {
        format!("{:.0} ms", v * 1000.0)
    } else {
        format!("{v:.1} s")
    }
}

/// How bad a share of failed requests is.
fn failure_color(f: f64, p: &Palette) -> egui::Color32 {
    if f > 0.05 {
        p.error
    } else if f > 0.01 {
        p.warning
    } else {
        p.ok
    }
}

fn tiles(ui: &mut egui::Ui, mesh: &Mesh, s: &Snapshot, p: &Palette) {
    use super::overview::stat;
    let ready: i64 = mesh.planes.iter().map(|c| c.ready).sum();
    let replicas: i64 = mesh.planes.iter().map(|c| c.replicas).sum();
    let plane_versions: Vec<&str> = mesh.planes.iter().map(|c| c.version.as_str()).collect();
    let on_plane = mesh
        .proxies
        .iter()
        .filter(|x| plane_versions.contains(&x.version.as_str()))
        .count();
    let off_plane = mesh.proxies.len() - on_plane;
    let injected = mesh.namespaces.iter().filter(|n| n.binding != Binding::None).count();
    let unlabelled = mesh.namespaces.len() - injected;

    super::card_columns(ui, 4, |cols| {
        stat(
            &mut cols[0],
            "Control plane",
            &format!("{ready}/{replicas}"),
            "istiod ready",
            if ready >= replicas && ready > 0 {
                p.ok
            } else {
                p.warning
            },
            p,
            |ui| {
                for plane in &mesh.planes {
                    ui.label(
                        RichText::new(format!("{}  ·  {}", plane.revision, plane.version))
                            .size(12.0)
                            .color(p.muted),
                    );
                }
            },
        );
        let caption = match s.gauge("proxies") {
            Some(connected) => format!("{connected:.0} connected to istiod"),
            None => "sidecars and gateways".into(),
        };
        stat(
            &mut cols[1],
            "Proxies",
            &mesh.proxies.len().to_string(),
            &caption,
            if off_plane == 0 { p.ok } else { p.warning },
            p,
            |ui| {
                let tip = format!("{on_plane} on a control plane's version · {off_plane} on another version");
                super::charts::segments(ui, &[(on_plane, p.ok), (off_plane, p.warning)], tip, p);
            },
        );
        stat(
            &mut cols[2],
            "Mesh namespaces",
            &injected.to_string(),
            "with injection on",
            p.accent,
            p,
            |ui| {
                if unlabelled > 0 {
                    ui.label(
                        RichText::new(format!("{unlabelled} more run proxies without it"))
                            .size(12.0)
                            .color(p.muted),
                    );
                }
            },
        );
        let (value, caption, color) = if s.gateway_pods == 0 {
            ("—".to_string(), "no gateways".to_string(), p.muted)
        } else {
            match s.rate("req") {
                Some(req) => {
                    let failed = share(s.rate("req.failed").unwrap_or(0.0), req);
                    (
                        per_second(req),
                        format!("{} failed", percent(failed)),
                        failure_color(failed, p),
                    )
                }
                None => ("…".to_string(), "collecting".to_string(), p.muted),
            }
        };
        stat(&mut cols[3], "Gateway traffic", &value, &caption, color, p, |_| {});
    });
}

/// A card with a title, a figure on the right, and `body` below.
fn titled(ui: &mut egui::Ui, title: &str, figure: &str, p: &Palette, body: impl FnOnce(&mut egui::Ui)) {
    super::card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(RichText::new(title).size(super::text::L).semibold());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(RichText::new(figure).size(super::text::XXL).semibold());
            });
        });
        ui.add_space(space::M);
        body(ui);
    });
}

fn waiting(s: &Snapshot) -> String {
    if s.rounds == 0 {
        "Reading…".into()
    } else {
        format!("Collecting samples, one every {} s…", metrics::INTERVAL.as_secs())
    }
}

fn requests_card(ui: &mut egui::Ui, s: &Snapshot, p: &Palette) {
    let figure = s.rate("req").map(per_second).unwrap_or_default();
    titled(ui, "Gateway requests", &figure, p, |ui| {
        if s.gateway_pods == 0 {
            ui.label(RichText::new("No gateway runs in this cluster.").color(p.muted));
            return;
        }
        let format = |v: f32| per_second(v as f64);
        let empty = waiting(s);
        super::charts::values(
            ui,
            &s.requests,
            metrics::INTERVAL.as_secs(),
            &format,
            &empty,
            p.accent,
            112.0,
            p,
        );
        ui.add_space(space::S);
        if let Some(req) = s.rate("req") {
            let failed = s.rate("req.failed").unwrap_or(0.0);
            let client = s.rate("req.4xx").unwrap_or(0.0);
            ui.label(
                RichText::new(format!(
                    "Failed {} ({})  ·  4xx {} ({})",
                    per_second(failed),
                    percent(share(failed, req)),
                    per_second(client),
                    percent(share(client, req)),
                ))
                .size(12.0)
                .color(p.muted),
            )
            .on_hover_text("Failed: a 5xx answer or none at all. 4xx: the request was refused as asked.");
        }
    });
}

fn pushes_card(ui: &mut egui::Ui, s: &Snapshot, p: &Palette) {
    let figure = s.rate("pushes").map(per_second).unwrap_or_default();
    titled(ui, "Config pushes", &figure, p, |ui| {
        let format = |v: f32| per_second(v as f64);
        let empty = waiting(s);
        super::charts::values(
            ui,
            &s.pushes,
            metrics::INTERVAL.as_secs(),
            &format,
            &empty,
            p.accent,
            112.0,
            p,
        );
        ui.add_space(space::S);
        if s.latest.is_some() {
            let errors = s.rate("push.errors").unwrap_or(0.0);
            let rejects = s.rate("rejects").unwrap_or(0.0);
            ui.label(
                RichText::new(format!(
                    "Send errors {}  ·  Rejected by proxies {}",
                    per_minute(errors),
                    per_minute(rejects)
                ))
                .size(12.0)
                .color(if errors + rejects > 0.0 { p.warning } else { p.muted }),
            )
            .on_hover_text(
                "istiod sends proxies their configuration (xDS) whenever the cluster or Istio objects change.",
            );
        }
    });
}

/// One key/value row whose value is plain text, optionally in a state colour.
fn fact(ui: &mut egui::Ui, key: &str, value: String, color: Option<egui::Color32>, tip: &str, p: &Palette) {
    super::kv_row(ui, key, p, |ui| {
        let r = ui.label(RichText::new(value).color(color.unwrap_or(p.text)));
        if !tip.is_empty() {
            r.on_hover_text(tip);
        }
    });
}

fn control_plane_card(ui: &mut egui::Ui, mesh: &Mesh, s: &Snapshot, p: &Palette) {
    super::card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new("Control plane").size(super::text::L).semibold());
        ui.add_space(space::S);
        if s.rounds > 0 && s.gauges.is_empty() {
            ui.label(RichText::new("istiod's metrics could not be read.").color(p.muted));
            return;
        }
        let none = "—".to_string();
        let warn_if = |bad: bool| bad.then_some(p.warning);
        super::rows(ui, |ui| {
            let connected = s.gauge("proxies");
            fact(
                ui,
                "Connected proxies",
                connected.map_or(none.clone(), |c| format!("{c:.0} of {}", mesh.proxies.len())),
                warn_if(connected.is_some_and(|c| (c as usize) < mesh.proxies.len())),
                "Proxies holding a configuration stream to istiod, against the proxies found in pods.",
                p,
            );
            let convergence = s.latest.as_ref().and_then(|pt| {
                let count = pt.rate("convergence.count");
                (count > 0.0).then(|| {
                    let avg = pt.rate("convergence.sum") / count;
                    let p99 = metrics::quantile(pt, "convergence.le.", 0.99);
                    format!("{} avg  ·  {} p99", seconds(avg), p99.map_or(none.clone(), seconds))
                })
            });
            fact(
                ui,
                "Push convergence",
                convergence.unwrap_or_else(|| "no pushes lately".into()),
                None,
                "How long a change takes to reach the proxies, over the last interval.",
                p,
            );
            let conflicts = s.gauge("conflicts").unwrap_or(0.0);
            fact(
                ui,
                "Config conflicts",
                format!("{conflicts:.0}"),
                warn_if(conflicts > 0.0),
                "Listeners or virtual-service hosts that clash, so one of them is ignored.",
                p,
            );
            fact(
                ui,
                "Services",
                format!(
                    "{:.0}  ·  {:.0} virtual services",
                    s.gauge("services").unwrap_or(0.0),
                    s.gauge("virtual_services").unwrap_or(0.0)
                ),
                None,
                "",
                p,
            );
            let not_ready = s.gauge("endpoints_not_ready").unwrap_or(0.0);
            let no_instances = s.gauge("eds_no_instances").unwrap_or(0.0);
            fact(
                ui,
                "Endpoints",
                format!("{not_ready:.0} not ready  ·  {no_instances:.0} clusters without any"),
                warn_if(not_ready > 0.0),
                "",
                p,
            );
            let injections = s.rate("injections");
            let failures = s.rate("injection.failures").unwrap_or(0.0);
            fact(
                ui,
                "Sidecar injection",
                injections.map_or(none.clone(), |i| {
                    format!("{}  ·  {} failed", per_minute(i), per_minute(failures))
                }),
                warn_if(failures > 0.0),
                "",
                p,
            );
            fact(
                ui,
                "Certificates",
                s.rate("certs")
                    .map_or(none.clone(), |c| format!("{} issued", per_minute(c))),
                None,
                "Workload certificates signed by istiod for mTLS.",
                p,
            );
            let expiry = s
                .gauge("min.root_expiry")
                .map(|t| (t - util::now().as_second() as f64) / 86_400.0);
            fact(
                ui,
                "Root certificate",
                expiry.map_or(none.clone(), |days| {
                    if days < 0.0 {
                        "expired".into()
                    } else {
                        format!("expires in {days:.0} days")
                    }
                }),
                expiry.and_then(|d| (d < 30.0).then_some(if d < 7.0 { p.error } else { p.warning })),
                "",
                p,
            );
            let cpu = s.rate("cpu");
            let memory = s.gauge("memory");
            fact(
                ui,
                "istiod usage",
                format!(
                    "{} CPU  ·  {} memory",
                    cpu.map_or(none.clone(), |c| util::fmt_cpu(c * 1000.0)),
                    memory.map_or(none.clone(), util::fmt_bytes)
                ),
                None,
                "",
                p,
            );
            fact(
                ui,
                "Uptime",
                s.gauge("min.uptime")
                    .map_or(none.clone(), |u| util::human_duration(u as i64)),
                None,
                "Of the most recently started istiod.",
                p,
            );
        });
    });
}

fn versions_card(ui: &mut egui::Ui, mesh: &Mesh, s: &Snapshot, p: &Palette) {
    super::card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new("Proxy versions").size(super::text::L).semibold());
        ui.add_space(space::S);
        if mesh.proxies.is_empty() {
            ui.label(RichText::new("No pod runs an Istio proxy yet.").color(p.muted));
            return;
        }
        let mut by_version: BTreeMap<&str, usize> = BTreeMap::new();
        for proxy in &mesh.proxies {
            *by_version.entry(proxy.version.as_str()).or_default() += 1;
        }
        let mut versions: Vec<(&str, usize)> = by_version.into_iter().collect();
        versions.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(a.0)));
        let top = versions.first().map_or(1, |v| v.1) as f32;
        for (version, count) in versions {
            let plane = mesh.planes.iter().find(|c| c.version == version);
            let hint = match plane {
                Some(c) => format!("control plane {}", c.revision),
                None => "no control plane runs this version".into(),
            };
            let shown = if version.is_empty() { "unknown" } else { version };
            let connected = s
                .gauge(&format!("proxies.version.{version}"))
                .map(|c| format!("  ·  {c:.0} connected"))
                .unwrap_or_default();
            super::charts::ranked(
                ui,
                "istio-versions",
                shown,
                &format!("{hint}{connected}"),
                count as f32 / top,
                &count.to_string(),
                p,
            );
        }
        let mut by_namespace: BTreeMap<&str, usize> = BTreeMap::new();
        for proxy in &mesh.proxies {
            *by_namespace.entry(proxy.namespace.as_str()).or_default() += 1;
        }
        let mut namespaces: Vec<(&str, usize)> = by_namespace.into_iter().collect();
        namespaces.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        ui.add_space(space::M);
        ui.label(
            RichText::new("MOST PROXIES")
                .size(11.0)
                .semibold()
                .extra_letter_spacing(0.6)
                .color(p.muted),
        );
        ui.add_space(space::XS);
        let top = namespaces.first().map_or(1, |v| v.1) as f32;
        for (namespace, count) in namespaces.into_iter().take(5) {
            super::charts::ranked(
                ui,
                "istio-namespaces",
                namespace,
                "",
                count as f32 / top,
                &count.to_string(),
                p,
            );
        }
    });
}

/// The `svc.*` rates of a point as `(service key, requests, failed, 4xx)`, busiest first.
fn services(point: &Point) -> Vec<(String, f64, f64, f64)> {
    let mut out: Vec<(String, f64, f64, f64)> = point
        .rates
        .iter()
        .filter_map(|(k, &v)| {
            let service = k.strip_prefix("svc.req.")?;
            Some((
                service.to_string(),
                v,
                point.rate(&format!("svc.failed.{service}")),
                point.rate(&format!("svc.4xx.{service}")),
            ))
        })
        .filter(|(_, req, _, _)| *req > 0.0)
        .collect();
    out.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out
}

fn services_card(ui: &mut egui::Ui, s: &Snapshot, p: &Palette, actions: &mut Vec<Action>) {
    const SHOWN: usize = 10;
    super::card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Services behind the gateways")
                    .size(super::text::L)
                    .semibold(),
            );
            ui.label(RichText::new("busiest first").color(p.muted));
        });
        ui.add_space(space::S);
        let Some(point) = &s.latest else {
            ui.label(RichText::new(waiting(s)).color(p.muted));
            return;
        };
        let rows = services(point);
        if rows.is_empty() {
            ui.label(RichText::new("No requests through the gateways in the last interval.").color(p.muted));
            return;
        }
        let shown = &rows[..rows.len().min(SHOWN)];
        let headers = [
            ("Service", None),
            ("Namespace", Some(180.0)),
            ("Requests", Some(100.0)),
            ("Failed", Some(100.0)),
            ("4xx", Some(100.0)),
        ];
        super::data_table(ui, "istio-services", &headers, shown.len(), p, |ui, row, column| {
            let (key, req, failed, client) = &shown[row];
            let (name, namespace) = metrics::split_service(key);
            match column {
                0 => {
                    if namespace.is_empty() {
                        ui.label(name);
                    } else if super::link(ui, name, p) {
                        actions.push(Action::Select(ObjRef::new("Service", namespace, name)));
                    }
                }
                1 => {
                    ui.label(RichText::new(namespace).color(p.muted));
                }
                2 => {
                    ui.label(per_second(*req));
                }
                3 => {
                    let f = share(*failed, *req);
                    ui.label(RichText::new(percent(f)).color(if f > 0.0 { failure_color(f, p) } else { p.muted }));
                }
                _ => {
                    ui.label(RichText::new(percent(share(*client, *req))).color(p.muted));
                }
            }
        });
        if rows.len() > SHOWN {
            ui.add_space(space::XS);
            ui.label(RichText::new(format!("and {} more", rows.len() - SHOWN)).color(p.muted));
        }
    });
}

fn code_name(code: &str) -> &'static str {
    match code {
        "0" => "no response",
        "200" => "OK",
        "201" => "Created",
        "202" => "Accepted",
        "204" => "No Content",
        "301" => "Moved Permanently",
        "302" => "Found",
        "304" => "Not Modified",
        "400" => "Bad Request",
        "401" => "Unauthorized",
        "403" => "Forbidden",
        "404" => "Not Found",
        "405" => "Method Not Allowed",
        "408" => "Request Timeout",
        "409" => "Conflict",
        "413" => "Payload Too Large",
        "429" => "Too Many Requests",
        "499" => "Client Closed Request",
        "500" => "Internal Server Error",
        "502" => "Bad Gateway",
        "503" => "Service Unavailable",
        "504" => "Gateway Timeout",
        _ => "",
    }
}

/// What an Envoy response flag means.
fn flag_meaning(flag: &str) -> &'static str {
    match flag {
        "UH" => "no healthy upstream",
        "UF" => "upstream connection failure",
        "UO" => "upstream overflow (circuit breaking)",
        "NR" => "no route configured",
        "URX" => "upstream retry limit exceeded",
        "NC" => "upstream cluster not found",
        "DT" => "request or connection took too long",
        "DC" => "downstream connection terminated",
        "LH" => "local health check failed",
        "UT" => "upstream request timeout",
        "LR" => "connection reset locally",
        "UR" => "upstream remote reset",
        "UC" => "upstream connection terminated",
        "DI" => "delayed by fault injection",
        "FI" => "aborted by fault injection",
        "RL" => "rate limited locally",
        "UAEX" => "denied by external authorization",
        "RLSE" => "rate limit service error",
        "IH" => "invalid header value",
        "SI" => "stream idle timeout",
        "DPE" => "downstream protocol error",
        "UPE" => "upstream protocol error",
        "UMSDR" => "upstream max stream duration reached",
        "OM" => "overload manager",
        "DF" => "DNS resolution failed",
        _ => "",
    }
}

/// The rates under `prefix`, largest first.
fn ranked_rates<'a>(point: &'a Point, prefix: &str) -> Vec<(&'a str, f64)> {
    let mut out: Vec<(&str, f64)> = point
        .rates
        .iter()
        .filter_map(|(k, &v)| Some((k.strip_prefix(prefix)?, v)))
        .filter(|(_, v)| *v > 0.0)
        .collect();
    out.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    out
}

fn codes_card(ui: &mut egui::Ui, s: &Snapshot, p: &Palette) {
    super::card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new("Response codes").size(super::text::L).semibold());
        ui.add_space(space::S);
        let Some(point) = &s.latest else {
            ui.label(RichText::new(waiting(s)).color(p.muted));
            return;
        };
        let codes = ranked_rates(point, "code.");
        if codes.is_empty() {
            ui.label(RichText::new("No requests in the last interval.").color(p.muted));
            return;
        }
        let total: f64 = codes.iter().map(|(_, v)| v).sum();
        for (code, rate) in codes.into_iter().take(8) {
            let amount = format!("{}  {}", percent(share(rate, total)), per_second(rate));
            super::charts::ranked(
                ui,
                "istio-codes",
                code,
                code_name(code),
                share(rate, total) as f32,
                &amount,
                p,
            );
        }
    });
}

fn flags_card(ui: &mut egui::Ui, s: &Snapshot, p: &Palette) {
    super::card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new("Response flags").size(super::text::L).semibold())
            .on_hover_text("Envoy's note of why a request did not get a normal answer.");
        ui.add_space(space::S);
        let Some(point) = &s.latest else {
            ui.label(RichText::new(waiting(s)).color(p.muted));
            return;
        };
        let flags = ranked_rates(point, "flag.");
        if flags.is_empty() {
            ui.label(RichText::new("None: every request in the last interval was answered normally.").color(p.muted));
            return;
        }
        let top = flags.first().map_or(1.0, |f| f.1);
        for (flag, rate) in flags.into_iter().take(8) {
            super::charts::ranked(
                ui,
                "istio-flags",
                flag,
                flag_meaning(flag),
                (rate / top) as f32,
                &per_second(rate),
                p,
            );
        }
    });
}

fn gateways_card(
    ui: &mut egui::Ui,
    conn: &Connection,
    mesh: &Mesh,
    s: &Snapshot,
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    let pods: Vec<Arc<kube::api::DynamicObject>> = conn
        .store("Pod")
        .map(|store| store.list())
        .unwrap_or_default()
        .into_iter()
        .filter(|pod| metrics::is_gateway(pod))
        .collect();
    if pods.is_empty() {
        return;
    }
    let usage = conn.metrics.read().unwrap().pods.clone();
    super::card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new("Gateways").size(super::text::L).semibold());
        ui.add_space(space::S);
        let headers = [
            ("Pod", None),
            ("Namespace", Some(150.0)),
            ("Version", Some(90.0)),
            ("Requests", Some(90.0)),
            ("CPU", Some(80.0)),
            ("Memory", Some(90.0)),
        ];
        super::data_table(ui, "istio-gateways", &headers, pods.len(), p, |ui, row, column| {
            let pod = &pods[row];
            let (namespace, name) = (util::namespace(pod), util::name(pod));
            let used = usage.get(&(namespace.to_string(), name.to_string()));
            match column {
                0 => {
                    if super::link(ui, name, p) {
                        actions.push(Action::Select(ObjRef::new("Pod", namespace, name)));
                    }
                }
                1 => {
                    ui.label(RichText::new(namespace).color(p.muted));
                }
                2 => {
                    let version = mesh
                        .proxies
                        .iter()
                        .find(|x| x.pod == name && x.namespace == namespace)
                        .map_or("", |x| x.version.as_str());
                    ui.label(version);
                }
                3 => {
                    let rate = s
                        .latest
                        .as_ref()
                        .and_then(|pt| pt.gateway_rates.get(&format!("{namespace}/{name}")));
                    ui.label(rate.map_or("—".into(), |r| per_second(*r)));
                }
                4 => {
                    ui.label(used.map_or("—".into(), |u| util::fmt_cpu(u.cpu)));
                }
                _ => {
                    ui.label(used.map_or("—".into(), |u| util::fmt_bytes(u.memory)));
                }
            }
        });
    });
}
