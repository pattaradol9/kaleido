//! The service map: who calls whom, drawn from the captured traffic.
//!
//! A box is a workload (a Deployment, StatefulSet and so on, not its individual pods), and a line
//! is the requests one sent another. Everything is derived from the rows the Traffic page already
//! holds, so the map costs the agent nothing.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use eframe::egui::{self, Color32, Pos2, Rect, RichText, Stroke, Vec2};

use super::space;
use crate::k8s::observe::{Resolver, Traffic};
use crate::theme::Palette;
use crate::theme::Weight as _;

pub struct MapNode {
    /// What identifies the box: `namespace/name` of the workload, or an address nobody claims.
    pub key: String,
    pub name: String,
    /// The line under the name: namespace and kind.
    pub scope: String,
}

pub struct MapEdge {
    pub from: usize,
    pub to: usize,
    pub requests: u32,
    pub errors: u32,
    /// Response times in microseconds, for the requests that got one.
    pub latencies: Vec<u64>,
    pub grpc: bool,
    pub dns: bool,
    /// Every request on this line was a database query.
    pub db: bool,
}

impl MapEdge {
    pub fn error_rate(&self) -> f32 {
        if self.requests == 0 {
            0.0
        } else {
            self.errors as f32 / self.requests as f32
        }
    }

    pub fn average_us(&self) -> Option<u64> {
        (!self.latencies.is_empty()).then(|| self.latencies.iter().sum::<u64>() / self.latencies.len() as u64)
    }

    pub fn percentile_us(&self, percent: usize) -> Option<u64> {
        if self.latencies.is_empty() {
            return None;
        }
        let mut sorted = self.latencies.clone();
        sorted.sort_unstable();
        let at = ((sorted.len() * percent).div_ceil(100)).clamp(1, sorted.len()) - 1;
        Some(sorted[at])
    }
}

#[derive(Default)]
pub struct Graph {
    pub nodes: Vec<MapNode>,
    pub edges: Vec<MapEdge>,
}

/// Where a box sits: which column, and which row in it.
pub struct MapLayout {
    pub cells: Vec<(usize, usize)>,
    /// How many boxes each column holds.
    pub per_layer: Vec<usize>,
}

fn is_error(t: &Traffic) -> bool {
    match t {
        Traffic::Http(h) => match h.grpc_status {
            Some(code) => code != 0,
            None => h.status == 0 || h.status >= 400,
        },
        Traffic::Dns(d) => d.rcode.as_deref() != Some("NOERROR"),
        Traffic::Query(q) => !q.ok,
    }
}

/// Adds up the rows into boxes and lines. DNS lookups are left out unless asked for, because every
/// workload talks to the cluster's DNS and the lines would bury the rest.
pub fn build(rows: &[Arc<Traffic>], resolver: Option<&Resolver>, include_dns: bool) -> Graph {
    let mut graph = Graph::default();
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut edge_at: HashMap<(usize, usize), usize> = HashMap::new();
    let mut node_for = |graph: &mut Graph, t: &Traffic, client: bool, ip: &str| -> usize {
        let named = resolver.and_then(|r| r.named_end(t, client));
        let (key, name, scope) = match named.as_ref().map(|n| &n.group) {
            Some(g) if g.namespace.is_empty() => (g.key(), g.name.clone(), g.kind.clone()),
            Some(g) => (g.key(), g.name.clone(), format!("{} · {}", g.namespace, g.kind)),
            None => (ip.to_string(), ip.to_string(), "not in this cluster".to_string()),
        };
        *index.entry(key.clone()).or_insert_with(|| {
            graph.nodes.push(MapNode { key, name, scope });
            graph.nodes.len() - 1
        })
    };
    // Oldest first, so boxes appear in the order the traffic did.
    for t in rows.iter().rev() {
        let (client, server, latency, grpc, dns, db) = match &**t {
            Traffic::Http(h) => (&h.client, &h.server, h.latency_us, h.is_grpc(), false, false),
            Traffic::Dns(d) if include_dns => (&d.client, &d.server, d.latency_us, false, true, false),
            Traffic::Dns(_) => continue,
            Traffic::Query(q) => (&q.client, &q.server, q.latency_us, false, false, true),
        };
        let (from, to) = (
            node_for(&mut graph, t, true, &client.ip),
            node_for(&mut graph, t, false, &server.ip),
        );
        if from == to {
            continue;
        }
        let edge = *edge_at.entry((from, to)).or_insert_with(|| {
            graph.edges.push(MapEdge {
                from,
                to,
                requests: 0,
                errors: 0,
                latencies: Vec::new(),
                grpc: false,
                dns: true,
                db: true,
            });
            graph.edges.len() - 1
        });
        let e = &mut graph.edges[edge];
        e.requests += 1;
        e.errors += u32::from(is_error(t));
        if latency > 0 {
            e.latencies.push(latency);
        }
        e.grpc |= grpc;
        e.dns &= dns;
        e.db &= db;
    }
    graph
}

/// Puts the boxes in columns, callers to the left of what they call, and orders each column to keep
/// the lines short. Cycles (A calls B and B calls A) are broken at one of their lines.
pub fn layout(graph: &Graph) -> MapLayout {
    let n = graph.nodes.len();
    let mut succ: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut indegree = vec![0usize; n];
    for e in &graph.edges {
        if !succ[e.from].contains(&e.to) {
            succ[e.from].push(e.to);
            indegree[e.to] += 1;
        }
    }
    // Depth-first from the boxes nobody calls, to find the lines that close a cycle.
    let mut starts: Vec<usize> = (0..n).collect();
    starts.sort_by(|a, b| (indegree[*a], &graph.nodes[*a].key).cmp(&(indegree[*b], &graph.nodes[*b].key)));
    let mut state = vec![0u8; n];
    let mut post = Vec::with_capacity(n);
    let mut back: BTreeSet<(usize, usize)> = BTreeSet::new();
    for start in starts {
        if state[start] != 0 {
            continue;
        }
        let mut stack = vec![(start, 0usize)];
        state[start] = 1;
        while let Some((node, next)) = stack.last().copied() {
            if let Some(&to) = succ[node].get(next) {
                stack.last_mut().expect("just peeked").1 += 1;
                match state[to] {
                    0 => {
                        state[to] = 1;
                        stack.push((to, 0));
                    }
                    1 => {
                        back.insert((node, to));
                    }
                    _ => {}
                }
            } else {
                state[node] = 2;
                post.push(node);
                stack.pop();
            }
        }
    }
    // Reverse post-order is a topological order of the lines that remain.
    let mut rank = vec![0usize; n];
    for &node in post.iter().rev() {
        for &to in &succ[node] {
            if !back.contains(&(node, to)) {
                rank[to] = rank[to].max(rank[node] + 1);
            }
        }
    }
    let layers = rank.iter().copied().max().map_or(0, |m| m + 1);
    let mut columns: Vec<Vec<usize>> = vec![Vec::new(); layers];
    for node in 0..n {
        columns[rank[node]].push(node);
    }
    for column in &mut columns {
        column.sort_by(|a, b| graph.nodes[*a].key.cmp(&graph.nodes[*b].key));
    }
    // Sweep a few times, putting each box near the average row of the boxes that call it.
    let mut row = vec![0usize; n];
    for column in &columns {
        for (i, &node) in column.iter().enumerate() {
            row[node] = i;
        }
    }
    for _ in 0..3 {
        for column in columns.iter_mut().skip(1) {
            let mut keyed: Vec<(f32, usize)> = column
                .iter()
                .map(|&node| {
                    let callers: Vec<usize> = (0..n)
                        .filter(|&c| rank[c] < rank[node] && succ[c].contains(&node) && !back.contains(&(c, node)))
                        .collect();
                    let at = if callers.is_empty() {
                        row[node] as f32
                    } else {
                        callers.iter().map(|&c| row[c] as f32).sum::<f32>() / callers.len() as f32
                    };
                    (at, node)
                })
                .collect();
            keyed.sort_by(|a, b| {
                a.0.total_cmp(&b.0)
                    .then(graph.nodes[a.1].key.cmp(&graph.nodes[b.1].key))
            });
            *column = keyed.into_iter().map(|(_, node)| node).collect();
            for (i, &node) in column.iter().enumerate() {
                row[node] = i;
            }
        }
    }
    MapLayout {
        cells: (0..n).map(|node| (rank[node], row[node])).collect(),
        per_layer: columns.iter().map(Vec::len).collect(),
    }
}

const NODE_W: f32 = 176.0;
const NODE_H: f32 = 48.0;
const GAP_X: f32 = 150.0;
const GAP_Y: f32 = 30.0;
const PAD: f32 = 28.0;

pub enum MapAction {
    /// Show the requests of one line in the list: the keys of the caller and the callee.
    OpenPair(String, String),
}

fn node_rect(layout: &MapLayout, node: usize, origin: Pos2) -> Rect {
    let (layer, row) = layout.cells[node];
    let tallest = layout.per_layer.iter().copied().max().unwrap_or(1);
    let offset = (tallest - layout.per_layer[layer]) as f32 / 2.0;
    let x = origin.x + PAD + layer as f32 * (NODE_W + GAP_X);
    let y = origin.y + PAD + (row as f32 + offset) * (NODE_H + GAP_Y);
    Rect::from_min_size(Pos2::new(x, y), Vec2::new(NODE_W, NODE_H))
}

/// The four points of the curve a line follows, from where it leaves the caller to where it
/// reaches the callee.
fn route(from: Rect, to: Rect, from_layer: usize, to_layer: usize) -> [Pos2; 4] {
    let pull = 70.0;
    if to_layer > from_layer {
        let (a, b) = (from.right_center(), to.left_center());
        let k = ((b.x - a.x) / 2.0).max(pull);
        [a, a + Vec2::new(k, 0.0), b - Vec2::new(k, 0.0), b]
    } else if to_layer == from_layer {
        // Same column: leave through the side that faces the other box.
        let down = to.center().y > from.center().y;
        let (a, b) = if down {
            (from.center_bottom(), to.center_top())
        } else {
            (from.center_top(), to.center_bottom())
        };
        let k = if down { pull } else { -pull };
        [a, a + Vec2::new(0.0, k), b - Vec2::new(0.0, k), b]
    } else {
        // A call back to an earlier column loops round the outside.
        let (a, b) = (from.left_center(), to.right_center());
        let k = ((a.x - b.x) / 2.0).max(pull);
        [a, a - Vec2::new(k, 0.0), b + Vec2::new(k, 0.0), b]
    }
}

fn bezier(pts: &[Pos2; 4], t: f32) -> Pos2 {
    let u = 1.0 - t;
    let (a, b, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
    Pos2::new(
        a * pts[0].x + b * pts[1].x + c * pts[2].x + d * pts[3].x,
        a * pts[0].y + b * pts[1].y + c * pts[2].y + d * pts[3].y,
    )
}

fn distance_to_segment(p: Pos2, a: Pos2, b: Pos2) -> f32 {
    let ab = b - a;
    let len2 = ab.length_sq();
    let t = if len2 == 0.0 {
        0.0
    } else {
        ((p - a).dot(ab) / len2).clamp(0.0, 1.0)
    };
    (p - (a + ab * t)).length()
}

fn edge_color(rate: f32, p: &Palette) -> Color32 {
    if rate >= 0.25 {
        p.error
    } else if rate > 0.0 {
        p.warning
    } else {
        p.ok
    }
}

fn touches(edge: &MapEdge, graph: &Graph, focus: &Option<String>) -> bool {
    match focus {
        None => true,
        Some(key) => graph.nodes[edge.from].key == *key || graph.nodes[edge.to].key == *key,
    }
}

fn latency_text(us: Option<u64>) -> String {
    us.map_or_else(|| "–".to_string(), super::network::fmt_latency)
}

pub fn show(
    ui: &mut egui::Ui,
    graph: &Graph,
    layout: &MapLayout,
    focus: &mut Option<String>,
    p: &Palette,
) -> Option<MapAction> {
    let layers = layout.per_layer.len();
    let tallest = layout.per_layer.iter().copied().max().unwrap_or(1);
    let size = Vec2::new(
        2.0 * PAD + layers as f32 * NODE_W + layers.saturating_sub(1) as f32 * GAP_X,
        2.0 * PAD + tallest as f32 * NODE_H + tallest.saturating_sub(1) as f32 * GAP_Y,
    );
    let mut action = None;
    super::scroll_within(
        ui,
        0.0,
        egui::ScrollArea::both().auto_shrink([false, false]),
        |area, ui| {
            area.show(ui, |ui| {
                let content = size;
                let size = size.max(ui.available_size());
                let (canvas, painter) = ui.allocate_painter(size, egui::Sense::click());
                // A small map sits a little below the top edge instead of hugging it.
                let origin = canvas.rect.min + Vec2::new(0.0, ((size.y - content.y) / 2.0).clamp(0.0, 80.0));
                painter.rect_filled(canvas.rect, 8.0, p.card);
                let rects: Vec<Rect> = (0..graph.nodes.len()).map(|n| node_rect(layout, n, origin)).collect();
                let pointer = canvas.hover_pos();
                let over_node = pointer.is_some_and(|ptr| rects.iter().any(|r| r.contains(ptr)));

                // Lines first, so the boxes sit on top of them.
                let mut hovered = None;
                let mut curves = Vec::with_capacity(graph.edges.len());
                for (i, e) in graph.edges.iter().enumerate() {
                    let pts = route(rects[e.from], rects[e.to], layout.cells[e.from].0, layout.cells[e.to].0);
                    if let Some(ptr) = pointer.filter(|_| !over_node) {
                        let samples: Vec<Pos2> = (0..=24).map(|s| bezier(&pts, s as f32 / 24.0)).collect();
                        let near = samples
                            .windows(2)
                            .map(|w| distance_to_segment(ptr, w[0], w[1]))
                            .fold(f32::MAX, f32::min);
                        if near < 7.0 && hovered.is_none_or(|(_, best)| near < best) {
                            hovered = Some((i, near));
                        }
                    }
                    curves.push(pts);
                }
                // The line closest to the pointer wins when several are in reach.
                let hovered = hovered.map(|(i, _)| i);
                for (i, e) in graph.edges.iter().enumerate() {
                    let pts = &curves[i];
                    let live = touches(e, graph, focus);
                    let mut color = edge_color(e.error_rate(), p);
                    if !live {
                        color = color.gamma_multiply(0.18);
                    }
                    let width = (1.2 + 1.3 * (1.0 + e.requests as f32).log2()).min(7.0)
                        + if hovered == Some(i) { 1.5 } else { 0.0 };
                    painter.add(egui::epaint::CubicBezierShape::from_points_stroke(
                        *pts,
                        false,
                        Color32::TRANSPARENT,
                        Stroke::new(width, color),
                    ));
                    // An arrowhead where the line meets the callee.
                    let tip = pts[3];
                    let back = (pts[3] - bezier(pts, 0.96)).normalized();
                    let side = Vec2::new(-back.y, back.x);
                    let size = 7.0 + width;
                    painter.add(egui::Shape::convex_polygon(
                        vec![
                            tip,
                            tip - back * size + side * size * 0.5,
                            tip - back * size - side * size * 0.5,
                        ],
                        color,
                        Stroke::NONE,
                    ));
                    if live {
                        let mid = bezier(pts, 0.5);
                        let text = if e.errors > 0 {
                            format!("{} · {} err", e.requests, e.errors)
                        } else {
                            e.requests.to_string()
                        };
                        let galley = painter.layout_no_wrap(text, egui::FontId::proportional(11.0), p.text);
                        let r = Rect::from_center_size(mid, galley.size() + Vec2::new(10.0, 4.0));
                        painter.rect(r, 8.0, p.bg, Stroke::new(1.0, color), egui::StrokeKind::Inside);
                        painter.galley(r.center() - galley.size() / 2.0, galley, p.text);
                    }
                }

                for (i, node) in graph.nodes.iter().enumerate() {
                    let rect = rects[i];
                    let response = ui.interact(rect, canvas.id.with(("node", i)), egui::Sense::click());
                    let focused = focus.as_deref() == Some(node.key.as_str());
                    let dimmed = focus.is_some()
                        && !focused
                        && !graph
                            .edges
                            .iter()
                            .any(|e| (e.from == i || e.to == i) && touches(e, graph, focus));
                    let border = if focused {
                        p.accent
                    } else if response.hovered() {
                        p.accent.gamma_multiply(0.6)
                    } else {
                        p.border
                    };
                    painter.rect(
                        rect,
                        8.0,
                        p.panel,
                        Stroke::new(if focused { 2.0 } else { 1.0 }, border),
                        egui::StrokeKind::Inside,
                    );
                    let alpha = if dimmed { 0.35 } else { 1.0 };
                    let name = painter.layout(
                        node.name.clone(),
                        egui::FontId::proportional(13.0),
                        p.text.gamma_multiply(alpha),
                        NODE_W - 20.0,
                    );
                    let scope = painter.layout(
                        node.scope.clone(),
                        egui::FontId::proportional(11.0),
                        p.muted.gamma_multiply(alpha),
                        NODE_W - 20.0,
                    );
                    let top = rect.top() + (NODE_H - name.size().y - scope.size().y - 2.0) / 2.0;
                    painter.galley(Pos2::new(rect.left() + 10.0, top), name.clone(), p.text);
                    painter.galley(Pos2::new(rect.left() + 10.0, top + name.size().y + 2.0), scope, p.muted);
                    if response.clicked() {
                        *focus = if focused { None } else { Some(node.key.clone()) };
                    }
                    response.on_hover_cursor(egui::CursorIcon::PointingHand);
                }

                if let Some(i) = hovered {
                    let e = &graph.edges[i];
                    let (from, to) = (&graph.nodes[e.from], &graph.nodes[e.to]);
                    canvas.clone().on_hover_ui_at_pointer(|ui| {
                        ui.label(RichText::new(format!("{} → {}", from.name, to.name)).semibold());
                        let kind = if e.dns {
                            "lookups"
                        } else if e.grpc {
                            "calls"
                        } else {
                            "requests"
                        };
                        ui.label(format!("{} {kind}", e.requests));
                        if e.errors > 0 {
                            ui.label(
                                RichText::new(format!("{} errors ({:.0}%)", e.errors, e.error_rate() * 100.0))
                                    .color(edge_color(e.error_rate(), p)),
                            );
                        }
                        ui.label(
                            RichText::new(format!(
                                "average {} · p95 {}",
                                latency_text(e.average_us()),
                                latency_text(e.percentile_us(95))
                            ))
                            .color(p.muted),
                        );
                        ui.add_space(space::XS);
                        ui.label(
                            RichText::new("Click to see these requests")
                                .size(super::text::XS)
                                .color(p.muted),
                        );
                    });
                    if canvas.clicked() {
                        action = Some(MapAction::OpenPair(from.key.clone(), to.key.clone()));
                    }
                } else if canvas.clicked() && !over_node {
                    *focus = None;
                }
            })
        },
    );
    action
}

#[cfg(test)]
mod tests {
    use kaleido_observe_proto::{Body, Endpoint, HttpExchange};

    use super::*;
    use crate::k8s::observe::{Group, Named};

    fn resolver() -> Resolver {
        let named = |ip: &str, name: &str| {
            (
                ip.to_string(),
                Named {
                    kind: "Pod",
                    namespace: "shop".into(),
                    name: format!("{name}-pod"),
                    group: Group {
                        kind: "Deployment".into(),
                        namespace: "shop".into(),
                        name: name.into(),
                    },
                    meshed: false,
                },
            )
        };
        Resolver::from_pairs([
            named("10.0.0.1", "web"),
            named("10.0.0.2", "api"),
            named("10.0.0.3", "db"),
            // A second pod of the same workload.
            named("10.0.0.4", "api"),
        ])
    }

    fn call(from: &str, to: &str, status: u16, latency_us: u64) -> Arc<Traffic> {
        Arc::new(Traffic::Http(HttpExchange {
            id: 0,
            node: "n".into(),
            time_ms: 0,
            latency_us,
            client: Endpoint {
                ip: from.into(),
                port: 1000,
            },
            server: Endpoint {
                ip: to.into(),
                port: 80,
            },
            method: "GET".into(),
            path: "/".into(),
            version: "HTTP/1.1".into(),
            request_headers: vec![],
            request_body: Body::default(),
            status,
            reason: String::new(),
            response_headers: vec![],
            response_body: Body::default(),
            grpc_status: None,
            tls: false,
            mesh: None,
        }))
    }

    #[test]
    fn pods_of_one_workload_share_a_box_and_calls_add_up() {
        let rows = vec![
            call("10.0.0.1", "10.0.0.2", 200, 1_000),
            call("10.0.0.1", "10.0.0.4", 500, 3_000),
            call("10.0.0.2", "10.0.0.3", 200, 500),
        ];
        let g = build(&rows, Some(&resolver()), false);
        assert_eq!(g.nodes.len(), 3, "web, api and db");
        assert_eq!(g.edges.len(), 2);
        let web_api = g.edges.iter().find(|e| g.nodes[e.from].name == "web").unwrap();
        assert_eq!((web_api.requests, web_api.errors), (2, 1));
        assert_eq!(web_api.average_us(), Some(2_000));
        assert_eq!(web_api.percentile_us(95), Some(3_000));
        assert!((web_api.error_rate() - 0.5).abs() < 1e-6);
    }

    #[test]
    fn addresses_nobody_claims_are_boxes_of_their_own() {
        let g = build(&[call("10.0.0.1", "93.184.216.34", 200, 10)], Some(&resolver()), false);
        let outside = g.nodes.iter().find(|n| n.key == "93.184.216.34").unwrap();
        assert_eq!(outside.scope, "not in this cluster");
    }

    #[test]
    fn calls_within_one_workload_make_no_line() {
        let g = build(&[call("10.0.0.2", "10.0.0.4", 200, 10)], Some(&resolver()), false);
        assert!(g.edges.is_empty());
    }

    #[test]
    fn dns_lookups_are_left_out_unless_asked_for() {
        use kaleido_observe_proto::DnsExchange;
        let lookup = Arc::new(Traffic::Dns(DnsExchange {
            id: 1,
            node: "n".into(),
            time_ms: 0,
            latency_us: 900,
            client: Endpoint {
                ip: "10.0.0.1".into(),
                port: 5000,
            },
            server: Endpoint {
                ip: "10.0.0.3".into(),
                port: 53,
            },
            name: "x".into(),
            qtype: "A".into(),
            rcode: Some("NXDOMAIN".into()),
            answers: vec![],
        }));
        assert!(
            build(std::slice::from_ref(&lookup), Some(&resolver()), false)
                .edges
                .is_empty()
        );
        let g = build(&[lookup], Some(&resolver()), true);
        assert!(g.edges[0].dns);
        assert_eq!(g.edges[0].errors, 1);
    }

    fn chain(keys: &[&str], edges: &[(usize, usize)]) -> Graph {
        Graph {
            nodes: keys
                .iter()
                .map(|k| MapNode {
                    key: k.to_string(),
                    name: k.to_string(),
                    scope: String::new(),
                })
                .collect(),
            edges: edges
                .iter()
                .map(|&(from, to)| MapEdge {
                    from,
                    to,
                    requests: 1,
                    errors: 0,
                    latencies: vec![],
                    grpc: false,
                    dns: false,
                    db: false,
                })
                .collect(),
        }
    }

    #[test]
    fn callers_sit_left_of_what_they_call() {
        // web -> api -> db, and web -> db directly: db must still be right of api.
        let g = chain(&["web", "api", "db"], &[(0, 1), (1, 2), (0, 2)]);
        let l = layout(&g);
        assert_eq!(l.cells.iter().map(|c| c.0).collect::<Vec<_>>(), vec![0, 1, 2]);
        assert_eq!(l.per_layer, vec![1, 1, 1]);
    }

    #[test]
    fn a_cycle_does_not_hang_and_still_gets_columns() {
        let g = chain(&["a", "b", "c"], &[(0, 1), (1, 2), (2, 0)]);
        let l = layout(&g);
        let mut layers: Vec<usize> = l.cells.iter().map(|c| c.0).collect();
        layers.sort_unstable();
        assert_eq!(layers.len(), 3);
        assert!(*layers.last().unwrap() <= 2);
        let seen: usize = l.per_layer.iter().sum();
        assert_eq!(seen, 3, "every box is placed once");
    }

    #[test]
    fn boxes_in_a_column_do_not_share_a_row() {
        let g = chain(&["web", "a", "b", "c"], &[(0, 1), (0, 2), (0, 3)]);
        let l = layout(&g);
        let mut rows: Vec<usize> = (1..4).map(|n| l.cells[n].1).collect();
        rows.sort_unstable();
        assert_eq!(rows, vec![0, 1, 2]);
    }

    #[test]
    fn a_caller_is_drawn_next_to_its_callees_when_that_shortens_lines() {
        // Two callers, each with its own callee: the callees follow their callers' order.
        let g = chain(&["a", "b", "x", "y"], &[(0, 2), (1, 3)]);
        let l = layout(&g);
        assert_eq!(l.cells[0].0, 0);
        let order = |n: usize| l.cells[n].1;
        assert_eq!(order(0) < order(1), order(2) < order(3));
    }

    #[test]
    fn nothing_to_draw_gives_an_empty_layout() {
        let l = layout(&Graph::default());
        assert!(l.cells.is_empty() && l.per_layer.is_empty());
    }

    #[test]
    fn percentiles_pick_the_rank_value() {
        let e = MapEdge {
            from: 0,
            to: 1,
            requests: 10,
            errors: 0,
            latencies: (1..=10).map(|n| n * 100).collect(),
            grpc: false,
            dns: false,
            db: false,
        };
        assert_eq!(e.percentile_us(50), Some(500));
        assert_eq!(e.percentile_us(95), Some(1_000));
    }
}
