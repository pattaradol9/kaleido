//! The Advisor page: the scan's findings folded into one topic per check, each with what it saw,
//! why it matters, how to fix it and the objects it was seen on. The cluster's platform namespaces
//! fold away unless asked for, so a managed cluster reads like the workloads it serves.

use std::collections::BTreeSet;

use eframe::egui::{self, Align, Layout, RichText, Stroke};

use super::{SecurityState, severity_color};
use crate::app::{Action, ObjRef, Op};
use crate::k8s::conn::Connection;
use crate::security::{Category, Finding, ScanReport, Severity, advisor as engine};
use crate::theme::Palette;
use crate::ui as kit;
use crate::ui::{Button, Icon, radius, size, space, text};

/// Height of one row in the Affected list: roomy enough to hit squarely.
const TARGET_ROW: f32 = 26.0;

/// The Affected list shows at least ten targets before it scrolls, whatever the page's scroll
/// view has left of the viewport.
const AFFECTED_HEIGHT: f32 = TARGET_ROW * 10.0 + space::XS;

/// The page's own view state, kept while the page is closed.
#[derive(Default)]
pub(super) struct ViewState {
    /// The severity the topics are filtered to; `None` shows everything.
    pub(super) filter: Option<Severity>,
    pub(super) search: String,
    /// Whether findings in the platform's own namespaces are shown. They are hidden by default:
    /// the cluster's plumbing is built the way its platform built it.
    pub(super) include_platform: bool,
    /// The check ids whose topic cards are open.
    pub(super) expanded: BTreeSet<String>,
}

pub(super) fn report(
    ui: &mut egui::Ui,
    state: &mut SecurityState,
    conn: &Connection,
    report: &ScanReport,
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    let shown: Vec<&Finding> = report
        .findings
        .iter()
        .filter(|finding| state.advisor.include_platform || !finding.platform)
        .filter(|finding| state.advisor.filter.is_none_or(|severity| finding.severity == severity))
        .filter(|finding| {
            state.advisor.search.is_empty()
                || finding.target.contains(&state.advisor.search)
                || engine::title(finding.check).contains(&state.advisor.search)
        })
        .collect();

    // One tile per severity, counted over what the filters let through.
    let tiles: Vec<(&str, usize, egui::Color32)> = Severity::ALL
        .iter()
        .map(|severity| {
            (
                severity.title(),
                shown.iter().filter(|f| f.severity == *severity).count(),
                severity_color(*severity, p),
            )
        })
        .collect();
    kit::card_columns(ui, tiles.len(), |cols| {
        for (col, (label, count, color)) in cols.iter_mut().zip(&tiles) {
            crate::ui::overview::stat(col, label, &count.to_string(), "findings", *color, p, |_| {});
        }
    });
    kit::card_gap(ui);

    super::notes_card(ui, report, crate::security::Benchmark::Kubernetes, p);

    // The filter bar: one fixed-height row so every control sits on the same middle line from the
    // severity chips through to the checkbox, centred in the gap around it.
    ui.add_space(space::L);
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), size::CONTROL),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.set_width(ui.available_width());
            let options = ["All", "Critical", "High", "Medium", "Low", "Info"];
            let selected = state
                .advisor
                .filter
                .map(|severity| 1 + Severity::ALL.iter().position(|s| *s == severity).unwrap_or(0))
                .unwrap_or(0);
            if let Some(index) = kit::segmented(ui, &options, selected, p) {
                state.advisor.filter = (index > 0).then(|| Severity::ALL[index - 1]);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                kit::checkbox(ui, &mut state.advisor.include_platform, "Platform components", p).on_hover_text(
                    "Show the findings inside kube-system and the platform's own namespaces, which are hidden by default",
                );
                kit::search_field(ui, &mut state.advisor.search, "Filter by target", 200.0, p);
            });
        },
    );
    ui.add_space(space::L);

    // The mesh gets its own section first: the routes and policies Envoy judges are what a
    // reviewer has to focus on, apart from the cluster's general findings.
    let mesh: Vec<&Finding> = shown.iter().filter(|f| f.category == Category::Mesh).copied().collect();
    let cluster: Vec<&Finding> = shown.iter().filter(|f| f.category != Category::Mesh).copied().collect();
    if !mesh.is_empty() {
        kit::section(ui, "Istio mesh", p);
        super::muted(
            ui,
            "Every VirtualService and AuthorizationPolicy, judged the way Envoy and the policy engine judge them.",
            p,
        );
        ui.add_space(space::S);
        for (check, findings) in groups(&mesh) {
            group_card(ui, state, conn, check, &findings, p, actions);
        }
    }
    if !cluster.is_empty() {
        kit::section(ui, "Cluster", p);
        ui.add_space(space::S);
        for (check, findings) in groups(&cluster) {
            group_card(ui, state, conn, check, &findings, p, actions);
        }
    }
}

/// The visible findings folded into one group per check, most severe and most common first.
fn groups(shown: &[&Finding]) -> Vec<(&'static str, Vec<Finding>)> {
    let mut map: std::collections::BTreeMap<&'static str, Vec<Finding>> = Default::default();
    for finding in shown {
        map.entry(finding.check).or_default().push((*finding).clone());
    }
    let mut groups: Vec<(&'static str, Vec<Finding>)> = map.into_iter().collect();
    groups.sort_by(|a, b| {
        a.1[0]
            .severity
            .cmp(&b.1[0].severity)
            .then_with(|| b.1.len().cmp(&a.1.len()))
            .then_with(|| engine::title(a.0).cmp(engine::title(b.0)))
    });
    groups
}

/// One topic: the check, how many objects it was seen on, and — once opened — why it matters, how
/// to fix it and where. Clicking a target opens the object in the details drawer.
fn group_card(
    ui: &mut egui::Ui,
    state: &mut SecurityState,
    conn: &Connection,
    check: &'static str,
    findings: &[Finding],
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    let severity = findings[0].severity;
    let title = engine::title(check);
    let open = state.advisor.expanded.contains(check);
    let toggle = |state: &mut SecurityState| {
        if open {
            state.advisor.expanded.remove(check);
        } else {
            state.advisor.expanded.insert(check.to_string());
        }
    };
    kit::card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        // A fixed-height header row: egui centres each widget against the height it has seen so
        // far, so the row is locked to the tallest control and everything shares its middle.
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), size::CONTROL),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.set_width(ui.available_width());
                kit::pill(ui, severity.title(), severity_color(severity, p), p);
                // The title is the row's one click: it folds the topic open and closed.
                if kit::link(ui, title, p) {
                    toggle(state);
                }
                kit::tag(ui, findings[0].category.title(), p.muted, p);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let chevron = if open { Icon::ChevronDown } else { Icon::ChevronRight };
                    if kit::icon_button(ui, chevron, if open { "Collapse" } else { "Expand" }, p).clicked() {
                        toggle(state);
                    }
                    ui.label(
                        RichText::new(format!(
                            "{} target{}",
                            findings.len(),
                            if findings.len() == 1 { "" } else { "s" }
                        ))
                        .size(text::S)
                        .color(p.muted),
                    );
                    // The fix sits left of its target count, so the action reads with what it acts on.
                    if engine::is_fixable(check)
                        && ui
                            .add(Button::new("Fix all", p).icon(Icon::Wrench))
                            .on_hover_text("Build a patch for every affected object and apply it after you confirm")
                            .clicked()
                    {
                        fix_all(conn, check, findings, actions);
                    }
                });
            },
        );
        if open {
            ui.add_space(space::M);
            kit::kv_row(ui, "Why", p, |ui| {
                ui.add(egui::Label::new(RichText::new(&findings[0].why).color(p.text)).wrap());
            });
            kit::kv_row(ui, "How to fix", p, |ui| {
                ui.add(egui::Label::new(RichText::new(&findings[0].fix).color(p.text)).wrap());
            });
            ui.add_space(space::M);
            kit::caption(ui, "Affected", p);
            ui.add_space(space::XS);
            if findings.len() > 10 {
                ui.allocate_ui(egui::vec2(ui.available_width(), AFFECTED_HEIGHT), |ui| {
                    kit::scroll_within(ui, space::L, egui::ScrollArea::vertical(), |area, ui| {
                        area.auto_shrink([false, true]).show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 0.0;
                            for (index, finding) in findings.iter().enumerate() {
                                target_row(ui, conn, finding, index + 1 == findings.len(), p, actions);
                            }
                        })
                    });
                });
            } else {
                for (index, finding) in findings.iter().enumerate() {
                    target_row(ui, conn, finding, index + 1 == findings.len(), p, actions);
                }
            }
        }
    });
    kit::card_gap(ui);
}

/// One affected object; the whole row is the click, highlighted while hovered and split from its
/// neighbours by a hairline, so a tight list stays easy to hit. Clicking opens the object in the
/// details drawer.
fn target_row(
    ui: &mut egui::Ui,
    conn: &Connection,
    finding: &Finding,
    last: bool,
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), TARGET_ROW), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), &finding.target));
    let painter = ui.painter();
    if response.hovered() {
        painter.rect_filled(rect, radius::M, p.hover());
    }
    if !last {
        painter.hline(
            rect.x_range(),
            rect.bottom() - 0.5,
            Stroke::new(1.0, p.border.gamma_multiply(0.7)),
        );
    }
    let mut job =
        egui::text::LayoutJob::simple_singleline(finding.target.clone(), egui::FontId::monospace(text::S), p.text);
    job.wrap = egui::text::TextWrapping::truncate_at_width((rect.width() - 2.0 * space::M).max(40.0));
    let galley = painter.layout_job(job);
    painter.galley(
        egui::pos2(rect.left() + space::M, rect.center().y - galley.size().y / 2.0),
        galley,
        p.text,
    );
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    // The tooltip is built only while hovered: the targets off the pointer format nothing.
    let response = if response.hovered() {
        response.on_hover_text(format!("{}\n\nClick to open in the details drawer", finding.target))
    } else {
        response
    };
    if response.clicked()
        && let Some(obj) = target_ref(conn, &finding.target)
    {
        actions.push(Action::Select(obj));
    }
}

/// The object behind a target string, when the target names one the drawer can open. Control-plane
/// targets like `API server` have no object and stay plain text.
fn target_ref(conn: &Connection, target: &str) -> Option<ObjRef> {
    let (kind, namespace, name, _) = target_parts(target)?;
    let key = conn.resolve_kind(kind).ok()?;
    Some(ObjRef::new(&key, &namespace, &name))
}

/// The parts of a target string: the kind as people write it, its namespace (empty for
/// cluster-scoped objects), its name, and the container for per-container checks.
fn target_parts(target: &str) -> Option<(&str, &str, &str, Option<&str>)> {
    let (kind, rest) = target.split_once(' ')?;
    // Role bindings trail their role's name; container findings trail the container's.
    let rest = rest.split(" (").next()?;
    if kind == "Namespace" {
        return Some((kind, "", rest, None));
    }
    let (ns, rest) = rest.split_once('/')?;
    let (name, container) = match rest.split_once(':') {
        Some((name, container)) => (name, Some(container)),
        None => (rest, None),
    };
    Some((kind, ns, name, container))
}

/// One merge patch per object for the check's fix, built from each object's live state, ready for
/// the confirmation. Findings that land on the same object — two containers of one workload —
/// share the object's single patch.
fn fix_all(conn: &Connection, check: &'static str, findings: &[Finding], actions: &mut Vec<Action>) {
    let mut per_object: Vec<(ObjRef, Vec<String>)> = Vec::new();
    for finding in findings {
        let Some((kind, ns, name, container)) = target_parts(&finding.target) else {
            continue;
        };
        let Ok(key) = conn.resolve_kind(kind) else {
            continue;
        };
        let objref = ObjRef::new(&key, ns, name);
        match container {
            Some(container) => {
                let entry = per_object.iter_mut().find(|(o, _)| *o == objref);
                match entry {
                    Some((_, containers)) => containers.push(container.to_string()),
                    None => per_object.push((objref, vec![container.to_string()])),
                }
            }
            None => {
                if !per_object.iter().any(|(o, _)| *o == objref) {
                    per_object.push((objref, Vec::new()));
                }
            }
        }
    }
    let mut patches: Vec<(ObjRef, serde_json::Value)> = Vec::new();
    let mut warning = String::new();
    for (objref, containers) in &per_object {
        let Some(obj) = conn
            .store(&objref.key)
            .and_then(|s| s.get(&objref.namespace, &objref.name))
        else {
            continue;
        };
        let names: Vec<&str> = containers.iter().map(String::as_str).collect();
        let Some((patch, why)) = engine::auto_fix(check, &obj, &names) else {
            continue;
        };
        if warning.is_empty() {
            warning = why.to_string();
        }
        patches.push((objref.clone(), patch));
    }
    if patches.is_empty() {
        actions.push(Action::Toast(
            "Nothing to fix: the objects are gone or unreadable since the scan".into(),
            true,
        ));
        return;
    }
    let message = format!(
        "{} object(s) will be patched as they stand now.\n\n{warning}",
        patches.len()
    );
    actions.push(Action::Confirm {
        title: format!("Auto fix: {}", engine::title(check)),
        message,
        op: Op::PatchMany(patches),
    });
}
