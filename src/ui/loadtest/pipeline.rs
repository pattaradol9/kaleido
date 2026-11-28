//! The configured routes and the request activity that k6 observed during a run.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Align, Color32, Layout, Pos2, Rect, RichText, Stroke, Vec2, pos2, vec2};

use crate::loadtest::envoy;
use crate::loadtest::preflight::{RouteHop, TrafficChain};
use crate::loadtest::record::WorkloadRef;
use crate::loadtest::run::{TRAFFIC_WINDOW, TrafficSample};
use crate::loadtest::stats::{Failure, HttpTarget};
use crate::theme::{Palette, Weight as _};
use crate::ui::{self as kit, margin_xy, radius, size, space, text};

const NODE_WIDTH: f32 = 148.0;
const NODE_HEIGHT: f32 = size::CONTROL * 3.0 + space::M;
const CONNECTOR_WIDTH: f32 = space::XL;
const FLIGHT: f32 = 1.2;
const SPREAD: f32 = 0.8;
const MAX_PARTICLES: u64 = 8;

pub(super) enum Mode<'a> {
    Analyze(&'a mut BTreeSet<WorkloadRef>),
    Preview,
    Live {
        samples: &'a VecDeque<Arc<TrafficSample>>,
        sending: bool,
        envoy: Option<&'a envoy::Routes>,
    },
}

#[derive(Default)]
struct Row<'a> {
    targets: Vec<&'a HttpTarget>,
    hops: &'a [RouteHop],
    hint: &'static str,
    failures: BTreeMap<Failure, u64>,
    protocol: Option<&'static str>,
    requests: u64,
    bursts: Vec<Burst>,
}

impl Row<'_> {
    fn burst(&mut self, age: f32, hops: usize, count: u64, failed: bool) {
        if count == 0 {
            return;
        }
        if let Some(burst) = self
            .bursts
            .iter_mut()
            .find(|b| b.age == age && b.hops == hops && b.failed == failed)
        {
            burst.count += count;
        } else {
            self.bursts.push(Burst {
                age,
                hops,
                count,
                failed,
            });
        }
    }
}

#[derive(Clone, Default)]
struct Candidates {
    indices: BTreeSet<usize>,
    uncertain: bool,
}

type Routes<'a> = BTreeMap<&'a HttpTarget, Candidates>;

struct Burst {
    age: f32,
    hops: usize,
    count: u64,
    failed: bool,
}

fn configured_rows(chains: &[TrafficChain]) -> (Vec<Row<'_>>, Routes<'_>) {
    let mut rows: Vec<Row<'_>> = Vec::new();
    let mut by_target = Routes::new();
    for chain in chains {
        let row = rows
            .iter()
            .position(|row| row.hops == chain.hops && row.targets[0].origin == chain.target.origin);
        let index = row.unwrap_or(rows.len());
        if let Some(index) = row {
            if !rows[index].targets.contains(&&chain.target) {
                rows[index].targets.push(&chain.target);
            }
        } else {
            rows.push(Row {
                targets: vec![&chain.target],
                hops: &chain.hops,
                ..Default::default()
            });
        }
        let candidates = by_target.entry(&chain.target).or_default();
        candidates.indices.insert(index);
        candidates.uncertain |= chain.ambiguous;
    }
    (rows, by_target)
}

fn target_matches(configured: &HttpTarget, observed: &HttpTarget) -> bool {
    if configured.origin != observed.origin
        || (!configured.method.is_empty() && !observed.method.is_empty() && configured.method != observed.method)
    {
        return false;
    }
    let mut actual = observed.path.split('/');
    configured.path.split('/').all(|part| {
        actual
            .next()
            .is_some_and(|value| value == part || (part == ":param" && !value.is_empty()))
    }) && actual.next().is_none()
}

fn related_rows(routes: &Routes<'_>, observed: &HttpTarget) -> Candidates {
    if let Some(exact) = routes.get(observed).filter(|_| !observed.method.is_empty()) {
        return exact.clone();
    }
    let matches: Vec<_> = routes.iter().filter(|(t, _)| target_matches(t, observed)).collect();
    let has_exact_path = matches.iter().any(|(t, _)| t.path == observed.path);
    let mut result = Candidates::default();
    for (target, branch) in matches {
        if has_exact_path && target.path != observed.path {
            continue;
        }
        result.indices.extend(&branch.indices);
        result.uncertain |= branch.uncertain;
    }
    result
}

fn select_gateway_route(
    routes: &envoy::Routes,
    rows: &[Row<'_>],
    candidates: &Candidates,
    target: &HttpTarget,
) -> Option<usize> {
    let gateway_for = |row: usize| rows[row].hops.iter().find(|hop| hop.kind == "Istio Gateway");
    let gateway = gateway_for(*candidates.indices.first()?)?;
    if candidates.indices.iter().any(|&row| gateway_for(row) != Some(gateway)) {
        return None;
    }
    let destination = routes.destination(&gateway.namespace, &gateway.name, target)?;
    let mut matched = candidates.indices.iter().copied().filter(|&row| {
        let hops = rows[row].hops;
        hops.iter().any(|hop| {
            hop.kind == "Service" && hop.namespace == destination.namespace && hop.name == destination.service
        }) && destination.virtual_service.is_none_or(|(namespace, name)| {
            hops.iter()
                .any(|hop| hop.kind == "Istio VS" && hop.namespace == namespace && hop.name == name)
        })
    });
    let selected = matched.next()?;
    matched.next().is_none().then_some(selected)
}

fn shared_hops(rows: &[Row<'_>], candidates: &Candidates) -> usize {
    let Some(first) = candidates.indices.first() else {
        return 0;
    };
    if candidates.uncertain && candidates.indices.len() == 1 {
        return 0;
    }
    rows[*first]
        .hops
        .iter()
        .enumerate()
        .take_while(|(index, hop)| {
            candidates
                .indices
                .iter()
                .all(|&other| rows[other].hops.get(*index) == Some(*hop))
        })
        .count()
}

fn add_observations<'a>(
    rows: &mut Vec<Row<'a>>,
    routes: &Routes<'_>,
    samples: &'a VecDeque<Arc<TrafficSample>>,
    envoy: Option<&envoy::Routes>,
    now: Instant,
) {
    let mut unknown = BTreeMap::new();
    let mut associations = BTreeMap::new();
    for sample in samples {
        let age = now.saturating_duration_since(sample.at);
        if age > TRAFFIC_WINDOW {
            continue;
        }
        let age = age.as_secs_f32();
        for (target, activity) in &sample.activity {
            let target = target.as_ref();
            let (row, hops) = *associations.entry(target).or_insert_with(|| {
                let candidates = target.map_or_else(Candidates::default, |t| related_rows(routes, t));
                if let Some(&first) = candidates.indices.first() {
                    if (candidates.uncertain || candidates.indices.len() > 1)
                        && let Some(selected) = envoy
                            .zip(target)
                            .and_then(|(routes, target)| select_gateway_route(routes, rows, &candidates, target))
                    {
                        rows[selected].hint = "Route matched in Envoy";
                        return (selected, rows[selected].hops.len());
                    }
                    let shared = shared_hops(rows, &candidates);
                    if candidates.uncertain || candidates.indices.len() > 1 {
                        rows[first].hint = if shared > 0 {
                            "Ambiguous requests use the shared path"
                        } else {
                            "The cluster route is uncertain"
                        };
                    }
                    return (first, shared);
                }
                // Keep the number of unplanned rows bounded while still showing their activity.
                let key = target.filter(|t| unknown.len() < 8 || unknown.contains_key(&Some(*t)));
                let index = *unknown.entry(key).or_insert_with(|| {
                    let index = rows.len();
                    let hint = if key.is_some() {
                        "No matching cluster route"
                    } else {
                        "Target unavailable or grouped"
                    };
                    rows.push(Row {
                        targets: key.into_iter().collect(),
                        hint,
                        ..Default::default()
                    });
                    index
                });
                (index, 0)
            });
            let row = &mut rows[row];
            row.requests += activity.requests;
            row.protocol = match (row.protocol, activity.protocol) {
                (Some(a), Some(b)) if a != b => Some("Mixed HTTP"),
                (a, b) => b.or(a),
            };
            for (&failure, &count) in &activity.failures {
                *row.failures.entry(failure).or_default() += count;
            }
            if age < FLIGHT + SPREAD {
                let failed = activity.failures.values().sum::<u64>();
                let stop = row.hops[..hops]
                    .iter()
                    .position(|hop| hop.problem.is_some())
                    .map_or(hops, |i| i);
                row.burst(age, stop, activity.responses, false);
                row.burst(age, 0, failed, true);
                row.burst(
                    age,
                    0,
                    activity.requests.saturating_sub(activity.responses + failed),
                    false,
                );
            }
        }
    }
}

pub(super) fn show(ui: &mut egui::Ui, chains: &[TrafficChain], mut mode: Mode<'_>, p: &Palette) {
    let (mut rows, routes) = configured_rows(chains);
    if let Mode::Live {
        samples,
        sending,
        envoy,
    } = mode
    {
        add_observations(&mut rows, &routes, samples, envoy, Instant::now());
        if sending && rows.iter().any(|row| !row.bursts.is_empty()) {
            ui.ctx().request_repaint_after(Duration::from_millis(32));
        }
        if !sending {
            for row in &mut rows {
                row.bursts.clear();
            }
        }
    }
    if rows.is_empty() {
        super::muted(ui, "No request routes available yet.", p);
    }
    for (index, diagram) in diagrams(&rows).iter().enumerate() {
        if index != 0 {
            ui.add_space(space::S);
        }
        egui::Frame::new()
            .fill(p.panel)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(radius::L)
            .inner_margin(margin_xy(space::M, space::M))
            .show(ui, |ui| {
                let area = egui::ScrollArea::horizontal().id_salt(("loadtest-pipeline", index));
                let (rects, size) = diagram.layout();
                kit::scroll_within(ui, 0.0, area, |area, ui| {
                    area.auto_shrink([false, true]).show_viewport(ui, |ui, viewport| {
                        let inset = ((viewport.width() - size.x) / 2.0).max(0.0);
                        let (canvas, _) = ui.allocate_exact_size(size + vec2(inset, 0.0), egui::Sense::hover());
                        let offset = canvas.min.to_vec2() + vec2(inset, 0.0);
                        let rects: Vec<_> = rects.iter().map(|rect| rect.translate(offset)).collect();
                        draw_diagram(ui, diagram, &rows, &rects, &mut mode, p);
                    })
                });
                activity_summary(ui, &diagram.endpoint, p);
            });
    }
}

struct Branch<'a> {
    hop: Option<&'a RouteHop>,
    children: Vec<usize>,
}

struct Diagram<'a> {
    endpoint: Row<'a>,
    branches: Vec<Branch<'a>>,
    paths: Vec<(usize, Vec<usize>)>,
}

impl<'a> Diagram<'a> {
    fn new() -> Self {
        Self {
            endpoint: Row::default(),
            branches: vec![Branch {
                hop: None,
                children: Vec::new(),
            }],
            paths: Vec::new(),
        }
    }

    fn add(&mut self, index: usize, row: &Row<'a>) {
        for &target in &row.targets {
            if !self.endpoint.targets.contains(&target) {
                self.endpoint.targets.push(target);
            }
        }
        self.endpoint.requests += row.requests;
        if self.endpoint.hint.is_empty() {
            self.endpoint.hint = row.hint;
        }
        self.endpoint.protocol = match (self.endpoint.protocol, row.protocol) {
            (Some(a), Some(b)) if a != b => Some("Mixed HTTP"),
            (a, b) => b.or(a),
        };
        for (&why, &count) in &row.failures {
            *self.endpoint.failures.entry(why).or_default() += count;
        }

        let mut parent = 0;
        let mut path = vec![parent];
        for hop in row.hops {
            let existing = self.branches[parent]
                .children
                .iter()
                .copied()
                .find(|&child| self.branches[child].hop == Some(hop));
            let child = existing.unwrap_or_else(|| {
                let child = self.branches.len();
                self.branches.push(Branch {
                    hop: Some(hop),
                    children: Vec::new(),
                });
                self.branches[parent].children.push(child);
                child
            });
            path.push(child);
            parent = child;
        }
        self.paths.push((index, path));
    }

    fn layout(&self) -> (Vec<Rect>, Vec2) {
        let mut rects = vec![Rect::NOTHING; self.branches.len()];
        let mut next_row = 0;
        self.place(0, 0, &mut next_row, &mut rects);
        let bounds = rects.iter().copied().reduce(|bounds, rect| bounds.union(rect)).unwrap();
        // The nodes sit inset from the canvas edge so the arrival pulse can ripple outside the
        // outermost boxes without the viewport clipping it.
        let pad = vec2(space::L, space::L);
        let rects = rects.iter().map(|rect| rect.translate(pad)).collect::<Vec<_>>();
        (rects, bounds.size() + pad * 2.0)
    }

    fn place(&self, node: usize, column: usize, next_row: &mut usize, rects: &mut [Rect]) -> f32 {
        let mut child_centers = self.branches[node]
            .children
            .iter()
            .map(|&child| self.place(child, column + 1, next_row, rects));
        let y = if let Some(first) = child_centers.next() {
            (first + child_centers.last().unwrap_or(first)) / 2.0
        } else {
            let y = *next_row as f32 * (NODE_HEIGHT + space::M) + NODE_HEIGHT / 2.0;
            *next_row += 1;
            y
        };
        let x = column as f32 * (NODE_WIDTH + CONNECTOR_WIDTH);
        rects[node] = Rect::from_min_size(pos2(x, y - NODE_HEIGHT / 2.0), vec2(NODE_WIDTH, NODE_HEIGHT));
        y
    }
}

fn diagrams<'a>(rows: &[Row<'a>]) -> Vec<Diagram<'a>> {
    let mut diagrams = Vec::new();
    let mut by_origin = BTreeMap::new();
    for (index, row) in rows.iter().enumerate() {
        let origin = row
            .targets
            .first()
            .filter(|_| !row.hops.is_empty())
            .map(|t| t.origin.as_str());
        let diagram = origin
            .and_then(|origin| by_origin.get(origin).copied())
            .unwrap_or_else(|| {
                let id = diagrams.len();
                diagrams.push(Diagram::new());
                if let Some(origin) = origin {
                    by_origin.insert(origin, id);
                }
                id
            });
        diagrams[diagram].add(index, row);
    }
    diagrams
}

fn activity_summary(ui: &mut egui::Ui, row: &Row<'_>, p: &Palette) {
    if row.requests == 0 {
        return;
    }
    ui.add_space(space::XS);
    ui.horizontal_wrapped(|ui| {
        let count = format!("{} requests in the last {} s", row.requests, TRAFFIC_WINDOW.as_secs());
        ui.label(RichText::new(count).size(text::S).color(p.muted));
        if !row.hint.is_empty() {
            ui.label(RichText::new(row.hint).size(text::S).color(p.muted));
        }
        if row.failures.len() > 1 {
            let mut failures: Vec<_> = row.failures.iter().collect();
            failures.sort_by_key(|&(_, count)| std::cmp::Reverse(*count));
            let mut summary: Vec<_> = failures
                .iter()
                .take(3)
                .map(|(why, count)| format!("{} × {count}", why.label()))
                .collect();
            if failures.len() > 3 {
                summary.push(format!("+{}", failures.len() - 3));
            }
            ui.label(RichText::new(summary.join(" · ")).size(text::S).color(p.error));
        }
        if row
            .failures
            .keys()
            .any(|reason| matches!(reason, Failure::Http(_) | Failure::Other | Failure::Timeout))
        {
            ui.label(RichText::new("Failing hop unverified").size(text::S).color(p.muted));
        }
    });
}

fn draw_diagram(
    ui: &mut egui::Ui,
    diagram: &Diagram<'_>,
    rows: &[Row<'_>],
    rects: &[Rect],
    mode: &mut Mode<'_>,
    p: &Palette,
) {
    let painter = ui.painter();
    let track = Stroke::new(2.5, p.tint(p.accent, p.border, 0.45));
    for (parent, branch) in diagram.branches.iter().enumerate() {
        let Some((&first, rest)) = branch.children.split_first() else {
            continue;
        };
        if let Some(&last) = rest.last() {
            let [start, junction, upper, _] = edge(rects[parent], rects[first]);
            let [_, _, lower, _] = edge(rects[parent], rects[last]);
            painter.line_segment([start, junction], track);
            painter.line_segment([upper, lower], track);
        }
        for &child in &branch.children {
            let [start, _, junction, end] = edge(rects[parent], rects[child]);
            let color = diagram.branches[child]
                .hop
                .filter(|hop| hop.problem.is_some())
                .map_or(track.color, |_| p.tint(p.error, p.border, 0.45));
            let stroke = Stroke::new(track.width, color);
            let start = if rest.is_empty() { start } else { junction };
            painter.line_segment([start, end], stroke);
            let arrow = space::S;
            painter.add(egui::Shape::line(
                vec![end + vec2(-arrow, -arrow), end, end + vec2(-arrow, arrow)],
                stroke,
            ));
        }
    }

    draw_endpoint(ui, &diagram.endpoint, rects[0], p);
    let sending = matches!(mode, Mode::Live { sending: true, .. });
    let (pulses, reached) = arrival_pulses(diagram, rows);
    for (index, branch) in diagram.branches.iter().enumerate().skip(1) {
        if let Some(hop) = branch.hop {
            let dim = sending && hop.problem.is_none() && !reached.contains(&index);
            draw_hop(ui, index, rects[index], hop, mode, pulses.get(&index).copied(), dim, p);
        }
    }
    for (index, path) in &diagram.paths {
        for burst in &rows[*index].bursts {
            draw_burst(ui.painter(), burst, &path[..=burst.hops], rects, p);
        }
    }
}

fn draw_endpoint(ui: &mut egui::Ui, row: &Row<'_>, rect: Rect, p: &Palette) {
    let endpoint = row.targets.first();
    let host = endpoint.map(|t| t.origin.split_once("://").map_or(t.origin.as_str(), |(_, host)| host));
    let name = endpoint.map_or("Other requests", |t| t.path.as_str());
    let failed = row.failures.values().sum::<u64>();
    let detail = if let Some((reason, count)) = row.failures.iter().next().filter(|_| row.failures.len() == 1) {
        format!("{} × {count}", reason.label())
    } else if failed > 0 {
        format!("{failed} failed")
    } else if let Some(protocol) = row.protocol {
        protocol.to_string()
    } else {
        let count = row.targets.iter().map(|t| t.display()).collect::<BTreeSet<_>>().len();
        if count > 1 {
            format!("+{}", count - 1)
        } else {
            String::new()
        }
    };
    let accent = if failed > 0 { p.error } else { p.accent };
    let endpoint = node(
        ui,
        0,
        rect,
        Node {
            kind: "Endpoint",
            namespace: host.unwrap_or_default(),
            name,
            detail: &detail,
            accent,
            emphasized: failed > 0,
            clickable: false,
            dim: false,
        },
        p,
    );
    let mut tooltip = row
        .targets
        .iter()
        .map(|t| format!("{} {}", t.method, t.display()))
        .collect::<Vec<_>>();
    if let Some(protocol) = row.protocol {
        tooltip.push(protocol.into());
    }
    for (reason, count) in &row.failures {
        tooltip.push(format!("{} · {count}", reason.label()));
    }
    if failed > 0 {
        tooltip.push("Observed by k6. The responding cluster hop is unverified.".into());
    }
    endpoint.on_hover_text(tooltip.join("\n"));
}

fn draw_hop(
    ui: &mut egui::Ui,
    index: usize,
    rect: Rect,
    hop: &RouteHop,
    mode: &mut Mode<'_>,
    pulse: Option<f32>,
    dim: bool,
    p: &Palette,
) {
    let clickable = hop.kind == "Workload" && matches!(mode, Mode::Analyze(_));
    let key = WorkloadRef::new(&hop.namespace, &hop.name);
    let watched = clickable && matches!(mode, Mode::Analyze(workloads) if workloads.contains(&key));
    let accent = if hop.problem.is_some() {
        p.error
    } else if watched {
        p.ok
    } else if hop.kind == "Ingress" {
        p.muted
    } else {
        p.accent
    };
    let detail = hop.problem.unwrap_or(&hop.detail);
    let title = format!(
        "{}/{}{}",
        hop.namespace,
        hop.name,
        hop.problem
            .map_or(String::new(), |problem| format!("\nKubernetes: {problem}"))
    );
    let response = node(
        ui,
        index,
        rect,
        Node {
            kind: hop.kind,
            namespace: &hop.namespace,
            name: &hop.name,
            detail,
            accent,
            emphasized: watched || hop.problem.is_some(),
            clickable,
            dim,
        },
        p,
    )
    .on_hover_text(title);
    if let Some(phase) = pulse {
        draw_pulse(ui.painter(), rect, phase, accent);
    }
    if response.clicked()
        && let Mode::Analyze(workloads) = mode
    {
        if watched {
            workloads.remove(&key);
        } else {
            workloads.insert(key);
        }
    }
}

fn edge(from: Rect, to: Rect) -> [Pos2; 4] {
    let x = (from.right() + to.left()) / 2.0;
    [
        from.right_center(),
        pos2(x, from.center().y),
        pos2(x, to.center().y),
        to.left_center(),
    ]
}

/// Nodes a burst is landing on right now with the arrival phase (0..1), plus every node any
/// in-flight burst travels through, so the untouched branches of the diagram dim instead.
fn arrival_pulses(diagram: &Diagram<'_>, rows: &[Row<'_>]) -> (BTreeMap<usize, f32>, BTreeSet<usize>) {
    let mut pulses = BTreeMap::new();
    let mut reached = BTreeSet::new();
    for (index, path) in &diagram.paths {
        let Some(&last) = path.last() else {
            continue;
        };
        if last == 0 {
            continue;
        }
        let full = path.len() - 1;
        for burst in &rows[*index].bursts {
            // Every node the particles pass through stays lit; the rest of the branch dims.
            reached.extend(path[..=burst.hops.min(full)].iter().copied());
            if burst.hops != full {
                continue;
            }
            let phase = (burst.age - FLIGHT) / SPREAD;
            if (0.0..1.0).contains(&phase) {
                pulses
                    .entry(last)
                    .and_modify(|e: &mut f32| *e = e.min(phase))
                    .or_insert(phase);
            }
        }
    }
    (pulses, reached)
}

fn draw_pulse(painter: &egui::Painter, rect: Rect, phase: f32, accent: Color32) {
    let fade = 1.0 - phase;
    // A soft fill glow and a bright border flash while the particles land, with a ring
    // rippling outward as they fade.
    painter.rect(
        rect,
        radius::M,
        faded(accent, (0.12 * fade * 255.0) as u8),
        Stroke::NONE,
        egui::StrokeKind::Inside,
    );
    painter.rect_stroke(
        rect,
        radius::M,
        Stroke::new(2.5, faded(accent, (0.9 * fade * 255.0) as u8)),
        egui::StrokeKind::Inside,
    );
    painter.rect_stroke(
        rect.expand(2.0 + 10.0 * phase),
        radius::M,
        Stroke::new(2.0, faded(accent, (0.75 * fade * fade * 255.0) as u8)),
        egui::StrokeKind::Outside,
    );
}

fn faded(color: Color32, alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha)
}

fn edge_length(points: &[Pos2; 4]) -> f32 {
    points.windows(2).map(|pair| pair[0].distance(pair[1])).sum()
}

fn point_on_route(edges: &[[Pos2; 4]], distance: f32) -> Option<Pos2> {
    let mut remaining = distance;
    for (i, edge) in edges.iter().enumerate() {
        if i > 0 {
            // The space between links is time spent inside the intermediate box.
            if remaining < space::M {
                return None;
            }
            remaining -= space::M;
        }
        for pair in edge.windows(2) {
            let direction = pair[1] - pair[0];
            let length = direction.length();
            if length > 0.0 && remaining <= length {
                return Some(pair[0] + direction * (remaining / length));
            }
            remaining -= length;
        }
    }
    None
}

fn draw_burst(painter: &egui::Painter, burst: &Burst, path: &[usize], rects: &[Rect], p: &Palette) {
    let edges: Vec<_> = path
        .windows(2)
        .map(|pair| edge(rects[pair[0]], rects[pair[1]]))
        .collect();
    let length = edges.iter().map(edge_length).sum::<f32>() + edges.len().saturating_sub(1) as f32 * space::M;
    let start = rects[path[0]];
    let particles = burst.count.min(MAX_PARTICLES) as usize;
    let color = if burst.failed { p.error } else { p.accent };
    for index in 0..particles {
        let progress = (burst.age - SPREAD * index as f32 / particles as f32) / FLIGHT;
        if !(0.0..1.0).contains(&progress) {
            continue;
        }
        let center = if edges.is_empty() {
            let x = egui::lerp(start.left() + space::M..=start.right() - space::M, progress);
            Some(pos2(x, start.bottom() - space::S))
        } else {
            point_on_route(&edges, progress * length)
        };
        if let Some(center) = center {
            painter.circle_filled(center, 4.0, p.tint(color, p.panel, 0.35));
            painter.circle_filled(center, 2.0, color);
        }
    }
}

struct Node<'a> {
    kind: &'a str,
    namespace: &'a str,
    name: &'a str,
    detail: &'a str,
    accent: Color32,
    emphasized: bool,
    clickable: bool,
    dim: bool,
}

fn node(ui: &mut egui::Ui, index: usize, rect: Rect, node: Node<'_>, p: &Palette) -> egui::Response {
    let dim = |color: Color32| {
        if node.dim {
            p.tint(color, p.panel, 0.55)
        } else {
            color
        }
    };
    let accent = dim(node.accent);
    let stroke = if node.emphasized {
        Stroke::new(1.5, accent)
    } else {
        Stroke::new(1.0, p.tint(accent, p.border, 0.40))
    };
    let fill = if node.emphasized {
        p.tint(node.accent, p.card, 0.10)
    } else {
        p.card
    };
    let fill = if node.dim { p.tint(fill, p.panel, 0.45) } else { fill };
    let sense = if node.clickable {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let response = ui.interact(rect, ui.id().with(("pipeline-node", index)), sense);
    ui.painter()
        .rect(rect, radius::M, fill, stroke, egui::StrokeKind::Inside);
    let mut content = ui.new_child(
        egui::UiBuilder::new()
            .id_salt(response.id)
            .max_rect(rect.shrink2(egui::vec2(space::M, space::S)))
            .layout(Layout::top_down(Align::Min)),
    );
    content.shrink_clip_rect(rect);
    content.spacing_mut().item_spacing.y = space::XXS;
    content.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = space::XXS;
        kit::dot(ui, accent);
        ui.label(RichText::new(node.kind).size(text::XS).semibold().color(accent));
    });
    if !node.namespace.is_empty() {
        content.add(egui::Label::new(RichText::new(node.namespace).size(text::XS).color(dim(p.muted))).truncate());
    }
    content.add(egui::Label::new(RichText::new(node.name).size(text::M).semibold().color(dim(p.text))).truncate());
    if !node.detail.is_empty() {
        content.add(egui::Label::new(RichText::new(node.detail).size(text::XS).color(accent)).truncate());
    }
    if node.clickable {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loadtest::stats::HttpActivity;

    fn target(path: &str) -> HttpTarget {
        HttpTarget {
            origin: "https://shop.test".into(),
            path: path.into(),
            method: "GET".into(),
        }
    }

    fn hop(kind: &'static str, name: &str) -> RouteHop {
        RouteHop {
            kind,
            name: name.into(),
            namespace: "test".into(),
            detail: String::new(),
            problem: None,
        }
    }

    #[test]
    fn the_gateway_is_shared_and_connectors_leave_and_enter_box_centers() {
        let chains = ["landing-web", "nginx-redirector"].map(|name| TrafficChain {
            target: target("/"),
            hops: vec![
                hop("Ingress", "web"),
                hop("Istio Gateway", "gateway"),
                hop("Istio VS", name),
                hop("Service", name),
                hop("Workload", name),
            ],
            ambiguous: true,
        });
        let (rows, _) = configured_rows(&chains);
        let diagrams = diagrams(&rows);
        assert_eq!(diagrams.len(), 1);
        let diagram = &diagrams[0];
        let first = &diagram.paths[0].1;
        let second = &diagram.paths[1].1;
        assert_eq!(&first[..3], &second[..3]);
        assert_ne!(first[3], second[3]);
        assert_eq!(diagram.branches[first[2]].children, [first[3], second[3]]);
        assert_eq!(diagram.branches.len(), 9);

        let (rects, _) = diagram.layout();
        let gateway = rects[first[2]];
        let upper = rects[first[3]];
        let lower = rects[second[3]];
        let [departure, fork, turn, arrival] = edge(gateway, upper);
        assert_eq!(departure, gateway.right_center());
        assert_eq!(arrival, upper.left_center());
        assert_eq!(gateway.center().y, (upper.center().y + lower.center().y) / 2.0);
        assert_eq!([departure, fork], edge(gateway, lower)[..2]);
        assert_eq!(
            point_on_route(
                &[edge(gateway, upper)],
                departure.distance(fork) + fork.distance(turn) / 2.0
            ),
            Some(fork.lerp(turn, 0.5))
        );
    }

    #[test]
    fn envoy_first_match_animates_only_the_selected_branch_to_its_workload() {
        let chains = ["redirector", "landing-web"].map(|name| TrafficChain {
            target: target("/"),
            hops: vec![
                hop("Istio Gateway", "gateway"),
                hop("Istio VS", name),
                hop("Service", name),
                hop("Workload", name),
            ],
            ambiguous: true,
        });
        let (mut rows, index) = configured_rows(&chains);
        let now = Instant::now();
        let samples = VecDeque::from([Arc::new(TrafficSample {
            at: now,
            activity: BTreeMap::from([(
                Some(target("/")),
                HttpActivity {
                    requests: 2,
                    responses: 2,
                    ..Default::default()
                },
            )]),
        })]);
        add_observations(&mut rows, &index, &samples, Some(&envoy::test_routes()), now);
        assert!(rows[0].bursts.is_empty());
        assert_eq!(rows[1].bursts[0].hops, 4);
        assert_eq!(rows[1].requests, 2);
    }

    #[test]
    fn arrivals_pulse_the_landed_workload_and_leave_the_idle_one_dimmed() {
        let chains = ["redirector", "landing-web"].map(|name| TrafficChain {
            target: target("/"),
            hops: vec![
                hop("Istio Gateway", "gateway"),
                hop("Istio VS", name),
                hop("Service", name),
                hop("Workload", name),
            ],
            ambiguous: true,
        });
        let (mut rows, index) = configured_rows(&chains);
        let now = Instant::now();
        let samples = VecDeque::from([Arc::new(TrafficSample {
            at: now - Duration::from_millis((FLIGHT * 1000.0 + 200.0) as u64),
            activity: BTreeMap::from([(
                Some(target("/")),
                HttpActivity {
                    requests: 2,
                    responses: 2,
                    ..Default::default()
                },
            )]),
        })]);
        add_observations(&mut rows, &index, &samples, Some(&envoy::test_routes()), now);
        let diagram = &diagrams(&rows)[0];
        let (pulses, reached) = arrival_pulses(diagram, &rows);
        let landed_path = &diagram.paths[1].1;
        let idle_path = &diagram.paths[0].1;
        let landed = landed_path.last().copied().unwrap();
        let idle = idle_path.last().copied().unwrap();
        assert_ne!(landed, idle);
        assert!(pulses[&landed] - 0.2 / SPREAD < 1e-3);
        // The whole traveled path stays lit, every node of the untouched branch dims.
        for &node in landed_path {
            assert!(reached.contains(&node));
        }
        for &node in &idle_path[2..] {
            assert!(!reached.contains(&node));
        }
        // The shared endpoint and gateway stay lit: the landing-web traffic passes through them.
        assert!(reached.contains(&idle_path[0]));
        assert!(reached.contains(&idle_path[1]));
        // Before the particles land there is still "reached" traffic, but no pulse yet.
        let (mut rows, index) = configured_rows(&chains);
        let samples = VecDeque::from([Arc::new(TrafficSample {
            at: now,
            activity: BTreeMap::from([(
                Some(target("/")),
                HttpActivity {
                    requests: 2,
                    responses: 2,
                    ..Default::default()
                },
            )]),
        })]);
        add_observations(&mut rows, &index, &samples, Some(&envoy::test_routes()), now);
        let diagram = &diagrams(&rows)[0];
        assert!(arrival_pulses(diagram, &rows).0.is_empty());
        assert!(!arrival_pulses(diagram, &rows).1.is_empty());
    }


    #[test]
    fn only_fresh_k6_samples_send_particles_and_only_along_shared_hops() {
        let chains = ["main", "other"].map(|name| TrafficChain {
            target: target("/items/:param"),
            hops: vec![hop("Ingress", "web"), hop("Service", name)],
            ambiguous: true,
        });
        let (mut rows, index) = configured_rows(&chains);
        assert!(rows.iter().all(|r| r.bursts.is_empty()));
        let now = Instant::now();
        let activity = HttpActivity {
            requests: 3,
            responses: 2,
            failures: BTreeMap::from([(Failure::Http(503), 1)]),
            protocol: Some("HTTP/2"),
        };
        let samples = VecDeque::from([Arc::new(TrafficSample {
            at: now,
            activity: BTreeMap::from([(Some(target("/items/123")), activity)]),
        })]);
        add_observations(&mut rows, &index, &samples, None, now);
        assert_eq!(rows[0].requests, 3);
        assert_eq!(
            rows[0]
                .bursts
                .iter()
                .map(|p| (p.hops, p.count, p.failed))
                .collect::<Vec<_>>(),
            [(1, 2, false), (0, 1, true),]
        );
        assert!(rows[1].bursts.is_empty());
        let diagrams = diagrams(&rows);
        assert_eq!(diagrams.len(), 1);
        assert_eq!(diagrams[0].endpoint.requests, 3);
        assert_eq!(diagrams[0].endpoint.failures[&Failure::Http(503)], 1);
        let (mut rows, _) = configured_rows(&chains);
        add_observations(
            &mut rows,
            &index,
            &samples,
            None,
            now + TRAFFIC_WINDOW + Duration::from_secs(1),
        );
        assert!(rows.iter().all(|r| r.requests == 0 && r.bursts.is_empty()));
    }
}


